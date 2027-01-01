use core::sync::atomic::{AtomicUsize, Ordering};

/// TF-A BL31 secure carve-out (TZRAM + SHM): 0x0..0x110000. The kernel must
/// never map or allocate here when booted via the BL31 chain (Task: bl31-smp).
/// TZC/SGRF will fault accesses otherwise.
pub const BL31_SECURE_RESERVED_END: usize = 0x0011_0000;

/// Lower bound for any physical address programmed into a DMA engine.
/// DMA masters bypass the EL1 MMU, so the 2 MiB page-table hole vm.rs leaves
/// around the BL31 carve-out cannot protect it from a wild descriptor: every
/// PA handed to a DMA register must clear this floor. A PA below it (e.g. a
/// `usize as u32` truncation folding a >=4 GiB high-DRAM pointer down) DMAs
/// straight into TF-A — the 2026-10-09 board incident class (PSCI SMC aborts
/// after a descriptor scribbled over BL31).
pub const DMA_FLOOR_PA: u64 = 0x20_0000;

/// True iff `pa` is safe to program into a 32-bit DMA engine: above the BL31
/// carve-out floor and inside the u32-addressable window.
#[inline]
pub fn dma_pa_ok(pa: u64) -> bool {
    pa >= DMA_FLOOR_PA && u32::try_from(pa).is_ok()
}

/// Fail-fast variant of [`dma_pa_ok`] for register-programming sites: a
/// violation means the caller handed a DMA engine a pointer into the TF-A
/// BL31 secure carve-out (or a truncated high-DRAM pointer) — a caller bug,
/// so panic into the kernel's safe-reset path rather than corrupt BL31.
#[inline]
pub fn dma_pa_assert(pa: u64) {
    assert!(
        dma_pa_ok(pa),
        "dma: PA {pa:#x} outside [0x{DMA_FLOOR_PA:#x}, 4GiB): programming it would corrupt the BL31 carve-out"
    );
}

pub const QEMU_VIRT_RAM_START: usize = 0x4000_0000;
pub const QEMU_VIRT_RAM_SIZE: usize = 0x1_0000_0000; // 4 GiB — pass -m 4096 to QEMU
pub const QEMU_VIRT_RAM_END: usize = QEMU_VIRT_RAM_START + QEMU_VIRT_RAM_SIZE;
pub const PAGE_SIZE_4K: usize = 4096;

#[allow(dead_code)]
pub const QEMU_UART_PL011_BASE: usize = 0x0900_0000;
pub const QEMU_GICD_BASE: usize = 0x0800_0000;
pub const QEMU_GICC_BASE: usize = 0x0801_0000;
// RK3588 uses a GICv3: a distributor plus a bank of per-core redistributors,
// and the CPU interface is reached through system registers (ICC_*_EL1) rather
// than MMIO.  Bases per the RK3588 TRM / mainline `rk3588s.dtsi`.
#[allow(dead_code)]
pub const RK3588_GICD_BASE: usize = 0xFE60_0000;
#[allow(dead_code)]
pub const RK3588_GICR_BASE: usize = 0xFE68_0000; // 8 cores × 0x20000 redistributor stride
#[allow(dead_code)]
pub const EDGE_NPU_MMIO_BASE: usize = 0x0A00_0000;

/// True only when BOTH the RK3588 driver feature AND the real-silicon
/// `soc-rk3588` feature are compiled in.  Gating on `soc-rk3588` (not just
/// `npu-rk3588`, which is default-on) guarantees QEMU/HVF builds NEVER read
/// the RK3588 NPU MMIO window at `0xFDAB_0000` — that access raises an
/// unrecoverable Synchronous External Abort under HVF (ISV=0).  Board
/// profiles (board-orangepi-5b / -5-plus / -5-ultra / -ai-station) carry
/// `soc-rk3588` directly (2026-10-28: the display-native-rk3588(s) features
/// no longer imply it — they must stay QEMU-virt-bootable for
/// test-vga-cli-rk3588), so real hardware still probes.
pub const fn rk3588_probe_enabled(npu_feat: bool, soc_feat: bool) -> bool {
    npu_feat && soc_feat
}
pub const ENABLE_RK3588_NPU_PROBE: bool =
    rk3588_probe_enabled(cfg!(feature = "npu-rk3588"), cfg!(feature = "soc-rk3588"));
pub const ENABLE_RK3588S_NPU_PROBE: bool =
    rk3588_probe_enabled(cfg!(feature = "npu-rk3588s"), cfg!(feature = "soc-rk3588"));
pub const ENABLE_HAILO_NPU_PROBE: bool = cfg!(feature = "npu-hailo");
pub const ENABLE_ETHOSU_NPU_PROBE: bool = cfg!(feature = "npu-ethosu");
pub const ENABLE_NVIDIA_NPU_PROBE: bool = cfg!(feature = "npu-nvidia");
pub const ENABLE_VENDOR_FW_NPU_PROBE: bool = cfg!(feature = "npu-vendor-fw");
pub const ENABLE_TI_TIDL_NPU_PROBE: bool = cfg!(feature = "npu-ti-tidl");
pub const ENABLE_INTEL_NPU_PROBE: bool = cfg!(feature = "npu-intel");
pub const ENABLE_AMD_XDNA_NPU_PROBE: bool = cfg!(feature = "npu-amd-xdna");
pub const ENABLE_OPEN_VTA_NPU_PROBE: bool = cfg!(feature = "npu-open-vta");
pub const ENABLE_CORAL_NPU_PROBE: bool = cfg!(feature = "npu-coral");
pub const ENABLE_VGA_MMIO: bool = cfg!(feature = "vga-mmio");
// Under qemu-hvf, run-hvf drops display-virtio-gpu (PCI ECAM probe is
// HVF-unsafe) so no accelerated scanout exists — software backend is the
// only option. Keep enforcement on for TCG / real hardware where an
// accelerated path is reachable.
pub const ENFORCE_VGA_ACCELERATION: bool = !cfg!(feature = "hvf-runtime");
// M.2 PCIe 2.0 GbE (RTL8111 / I211-AT scaffold)
pub const ENABLE_M2_PCIE_GBE: bool = cfg!(feature = "net-m2-pcie-gbe");

pub const RK3588_NPU_MMIO_BASE: usize = 0xFDAB_0000;
// RK3588S shares the same NPU silicon (6 TOPS ×3) and the same MMIO base as
// RK3588 — the only difference is the single-die package (no PCIe x4, fewer
// USB3 lanes).  Use a separate probe constant so build features can target the
// single-die variant explicitly without also enabling the full-die driver.
pub const RK3588S_NPU_MMIO_BASE: usize = 0xFDAB_0000;

/// The three RKNPU cores' MMIO bases on RK3588/RK3588S — 0x10000 stride, per
/// the DTS `rknpu@fdab0000` reg triple and mainline `drivers/accel/rocket`.
/// Core 0 == `RK3588S_NPU_MMIO_BASE`.  The GPL `rknpu_job.c` dispatches a
/// multi-core job by committing the SAME `commit_pc` sequence to each core's
/// base (`rknpu_dev->base[i]`) and waiting for all `use_core_num` completion
/// IRQs — the wiring the LLM needs to reach RKLLM's 3-core throughput.
pub const RK3588_NPU_CORE_BASES: [usize; 3] = [0xFDAB_0000, 0xFDAC_0000, 0xFDAD_0000];

/// Per-core RKNPU IOMMU banks from the public RK3588/RK3588S DTS:
/// core0/top has two banks at FDAB9000/FDABA000, while core1/core2 expose
/// one bank each at FDACA000/FDADA000. A zero entry means "no bank"; do not
/// touch the guessed `core_base+0x9000` slots for cores 1/2.
pub const RK3588_NPU_CORE_MMU_BANKS: [[usize; 2]; 3] = [
    [0xFDAB_9000, 0xFDAB_A000],
    [0xFDAC_A000, 0],
    [0xFDAD_A000, 0],
];
// M.2 PCIe GbE BAR0 stub.  The actual BAR is assigned at runtime by the PCI
// enumerator; this constant is a placeholder used before BAR probing.
pub const M2_GBE_MMIO_BAR_STUB: usize = 0x0F00_0000;

// ── Storage interface probe flags ────────────────────────────────────────────
pub const ENABLE_SPI_FLASH: bool = cfg!(feature = "blk-spi-flash");
pub const ENABLE_NVME_M2: bool = cfg!(feature = "blk-nvme-m2");
pub const ENABLE_EMMC: bool = cfg!(feature = "blk-emmc");
pub const ENABLE_TF_SDMMC: bool = cfg!(feature = "blk-tf-sdmmc");

// RK3588S storage MMIO bases (source: RK3588 TRM, SPRUG04).
// All addresses are above 0x8000_0000 and therefore guarded by compile-time
// feature flags — never probed at runtime on QEMU.
/// SPI0 master controller — NOR Flash ROM (16 MB W25Q128 / GD25Q128).
///
/// 2026-11-04: was `0xFE8A_0000`, which is not an SPI block in the mainline
/// DTS; rk3588-base.dtsi:2119 puts `spi0` at `0xFEB0_0000`.
pub const RK3588S_SPI0_BASE: usize = 0xFEB0_0000;
/// SPI4 master controller (rk3588-base.dtsi:2687, `spi@fecb0000`).
pub const RK3588_SPI4_BASE: usize = 0xFECB_0000;
/// eMMC host controller (SDHCI CQE, HS400 up to 200 MHz, max 256 GB).
pub const RK3588S_EMMC_BASE: usize = 0xFE2E_0000;
/// SDMMC0 host controller — TF/microSD slot (data only, no OS boot).
pub const RK3588S_SDMMC0_BASE: usize = 0xFE2B_0000;
/// M.2 `PCIe` 4.0 x4 `NVMe` BAR0 stub.  Replaced by the PCI enumerator with
/// the real BAR0 value from `PCIe` configuration space at runtime.
pub const M2_NVME_BAR_STUB: usize = 0x0F10_0000;
pub const HAILO_NPU_MMIO_BASE: usize = 0x0B00_0000;
pub const ETHOSU_NPU_MMIO_BASE: usize = 0x0C00_0000;
pub const NVIDIA_NVDLA_MMIO_BASE: usize = 0x1588_0000;
pub const VENDOR_FW_MAILBOX_BASE: usize = 0x0D00_0000;
// TI AM62x C7x+MMA (TIDL) — MMA accelerator register space.
// Source: TI AM62x TRM (SPRUJ40) — C7x+MMA subsystem base at C7X_MMA_0.
pub const TI_TIDL_MMIO_BASE: usize = 0x7D00_0000;
// Intel NPU (AI Boost) — found on Meteor Lake / Lunar Lake / Arrow Lake SoCs.
// Intel does not publish a public TRM for the VPU; the BAR0 register layout
// used here was cross-checked against public sources that document the same
// silicon (drivers/accel/ivpu headers).  On x86 hosts the NPU is a PCIe
// endpoint whose BAR0 maps the VPU register space; this constant is the
// AArch64 placeholder used until the PCIe enumerator rewrites it with the
// real BAR.
pub const INTEL_NPU_MMIO_BASE: usize = 0x6700_0000;
// AMD XDNA NPU (Ryzen AI) — Phoenix / Hawk Point / Strix Point silicon.
// AMD does not publish a public TRM for the XDNA AIE-ML array; the register
// layout used here was cross-checked against public sources that document
// the same silicon (drivers/accel/amdxdna headers).  PCIe BAR-mapped;
// constant is the AArch64 placeholder.
pub const AMD_XDNA_NPU_MMIO_BASE: usize = 0x6800_0000;
// Open-source NPU — Versatile Tensor Accelerator (VTA) by TVM.
// Reference: TVM VTA hardware design (apache/tvm vta/hardware) — fully open
// RTL + ISA, instantiated on Xilinx/Intel FPGAs and a few SoCs (PYNQ-Z2,
// Ultra96-V2).  Register layout matches `VTA_FETCH_HANDLE` + `VTA_CMD_Q`.
pub const OPEN_VTA_NPU_MMIO_BASE: usize = 0x6900_0000;
// Google Coral Edge TPU (Apex M.2 / mini-PCIe variant) — Asus Tinker Edge T,
// Coral Dev Board Mini, and the M.2 Accelerator A+E key.  Reference: Google
// `libedgetpu` driver (google-coral/libedgetpu) APEX register layout.  PCIe
// BAR0; constant is the AArch64 placeholder used until the PCIe enumerator
// rewrites it with the real BAR (Coral PCI vendor 0x1AC1, device 0x089A).
pub const CORAL_EDGE_TPU_MMIO_BASE: usize = 0x6A00_0000;
// Native scanout framebuffer base. MUST sit ABOVE the dynamic heap and OUTSIDE
// the frame-allocator range, or the bump allocator hands this region out to a
// later allocation that overwrites the live framebuffer while the display
// controller is scanning it (→ sheared/flickering image). 0xE000_0000 is in
// low DRAM (Normal-WB mapped, < 0xF000_0000 peripheral boundary); the frame
// allocator is capped to 0xE000_0000 on rk3588 so [0xE000_0000, 0xF000_0000)
// (256 MiB) is reserved for the 32 MiB double-buffer. Must match `const FB` in
// main.rs and `FRAMEBUFFER_BASE` in display_rk3588.rs.
pub const VGA_MMIO_BASE: usize = 0xE000_0000;

// rk3588 dynamic-heap ceiling: heap may grow up to here; [ceiling,
// VGA_MMIO_BASE) stays with the page-frame allocator
// (MicroPython GC 128 MiB, camera/RKVDEC/GPU buffers, process PTs — well
// under 500 MiB worst-case) and [VGA_MMIO_BASE, 0xF000_0000) remains the
// scanout FB carve-out.  The heap is what LLM resident packs and the NPU
// DMA weight-staging cache draw from (both must be u32-addressable, so
// they cannot move to high DRAM); see `init_dynamic_heap`.
// Raised 0xB000_0000 -> 0xD000_0000 (2026-08-23): the default board model
// is now Qwen2.5-1.5B — resident pack (1.12 GiB) + int8 staging cache
// (~1.09 GiB) + boot working set (~0.6 GiB) = ~2.8 GiB, which OOM'd the
// 2.75 GiB ceiling (board: "OOM! size=1116179968 bump=1870519328
// end=2952790016") and silently degraded to 256 KiB-window SD paging at
// 0.14 tok/s.  The page-frame allocator keeps [0xD000_0000, 0xE000_0000)
// = 256 MiB (MicroPython GC 128 MiB + camera/RKVDEC/GPU buffers — tight
// but sufficient when the LLM is the workload; revisit if 4K GUI + camera
// + LLM must run simultaneously).  The durable fix for 3B/4B-class packs
// is the high-DRAM MODEL_HEAP once [4 GiB, ram_end) gets MMU-mapped and
// sweep-validated (see the 2026-07-04 disable note in main.rs — root
// cause was allocating from UNMAPPED high DRAM).
#[cfg(feature = "soc-rk3588")]
pub const RK3588_HEAP_CEILING: usize = 0xD000_0000;

// High-DRAM model region (16-GB Orange Pi 5B): [4 GiB, 16 GiB), mapped as
// 1-GiB Normal-WB execute-never L1 blocks by `vm::bootstrap_identity_map`
// and handed to `allocator::MODEL_HEAP` at boot.  NOT DMA-visible — the
// NPU's DMA registers and VOP2's fb address are 32-bit, so device-facing
// buffers must come from the low heap / frame allocator.  Holds resident
// LLM packs (0.7–2.5 GB each) and other large CPU-only buffers, so the
// bigger alt-models no longer compete with the NPU staging cache for the
// 2.7-GiB low heap.
/// Write/readback sweep over a candidate high-DRAM window, run BEFORE
/// `allocator::MODEL_HEAP` is allowed to place free-list nodes there.
/// Two strided passes with address-derived patterns (second pass
/// complemented) catch the mapped-but-absent and aliasing failure modes
/// the 2026-07-04 incident exposed; a genuine bus abort on truly absent
/// DRAM still faults loudly at boot, which beats silent free-list
/// corruption at first `llm open`.  Stride 32 MiB + both window edges:
/// ~260 probe points for the 8-GB board, microseconds of boot time.
/// 2026-11-06: also built for qemu-hvf (MoE packs need the high-DRAM
/// MODEL_HEAP on QEMU too — the window there is contiguous virt RAM).
#[cfg(any(feature = "soc-rk3588", feature = "qemu-hvf"))]
pub fn sweep_validate_high_dram(base: usize, end: usize) -> bool {
    const STRIDE: usize = 32 * 1024 * 1024;
    if base >= end || end - base < 64 {
        return false;
    }
    let probe = |pass: u64| -> bool {
        let mut addr = base;
        loop {
            let pattern = (addr as u64 ^ 0xA5A5_5A5A_C3C3_3C3Cu64) ^ pass;
            // SAFETY: `addr` lies inside the identity-mapped, clamped
            // high-DRAM window; nothing else uses it before MODEL_HEAP init.
            unsafe { core::ptr::write_volatile(addr as *mut u64, pattern) };
            if addr == end - 8 {
                break;
            }
            addr = (addr + STRIDE).min(end - 8);
        }
        let mut addr = base;
        loop {
            let pattern = (addr as u64 ^ 0xA5A5_5A5A_C3C3_3C3Cu64) ^ pass;
            // SAFETY: as above.
            let got = unsafe { core::ptr::read_volatile(addr as *const u64) };
            if got != pattern {
                return false;
            }
            if addr == end - 8 {
                break;
            }
            addr = (addr + STRIDE).min(end - 8);
        }
        true
    };
    probe(0) && probe(u64::MAX)
}

#[cfg(feature = "board-orangepi-5b")]
pub const RK3588_HIGH_DRAM_BASE: usize = 0x1_0000_0000;
#[cfg(feature = "board-orangepi-5b")]
pub const RK3588_HIGH_DRAM_END: usize = 0x4_0000_0000;

// ── RK3588 MIPI CSI / D-PHY / ISP probe flags ───────────────────────────────
pub const ENABLE_RK3588_MIPI_CSI: bool = cfg!(feature = "camera-rk3588");
pub const ENABLE_RK3588S_MIPI_CSI: bool = cfg!(feature = "camera-rk3588s");

// RK3588 has two independent MIPI-CSI2 host controllers, each supporting
// up to 4 data lanes and one clock lane.  The D-PHY receiver is shared
// between the CSI port and the DSI TX on the same physical lanes.
//
// Source: Rockchip RK3588 TRM §16 (MIPI), §17 (ISP).

/// MIPI CSI-2 Host Controller 0 base address.
pub const RK3588_MIPI_CSI2_HOST0_BASE: usize = 0xFD80_0000;
/// MIPI CSI-2 Host Controller 1 base address.
pub const RK3588_MIPI_CSI2_HOST1_BASE: usize = 0xFD81_0000;

/// MIPI D-PHY 0 (RX) base — serves CSI-2 Host 0.
pub const RK3588_DPHY_RX0_BASE: usize = 0xFD82_0000;
/// MIPI D-PHY 1 (RX) base — serves CSI-2 Host 1.
pub const RK3588_DPHY_RX1_BASE: usize = 0xFD83_0000;
/// MIPI D-PHY 2 (TX/RX combo) — serves MIPI DSI TX or extra CSI RX.
pub const RK3588_DPHY_TXRX2_BASE: usize = 0xFD84_0000;

/// RKISP0 (Image Signal Processor) — CSI port 0 → ISP pipeline.
pub const RK3588_ISP0_BASE: usize = 0xFD8D_0000;
/// RKISP1 (Image Signal Processor) — CSI port 1 → ISP pipeline.
pub const RK3588_ISP1_BASE: usize = 0xFD8E_0000;

// ── RK3588 Mali-G610 GPU ─────────────────────────────────────────────────────
// Source: Rockchip RK3588 TRM §35 — GPU subsystem.
pub const ENABLE_MALI_GPU: bool = cfg!(any(
    feature = "gpu-mali-rk3588",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
));
/// Mali-G610 MP4 GPU register base address.
pub const RK3588_MALI_GPU_BASE: usize = 0xFB00_0000;
/// CSF acceleration path enabled (firmware MCU + command-stream queues).
/// Distinct from `ENABLE_MALI_GPU` (legacy probe) — gated on the new feature.
pub const ENABLE_MALI_CSF: bool = cfg!(feature = "mali-csf");

// ── RK3588 USB controller bases ──────────────────────────────────────────────
// Source: Rockchip RK3588 TRM §14 — USB.
// The RK3588 has two DWC3 (USB 3.0 OTG) controllers and two dedicated
// USB 2.0 host controllers (EHCI+OHCI).
pub const ENABLE_USB_DWC3: bool = cfg!(any(
    all(feature = "usb-host", feature = "soc-rk3588"),
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
));
/// USB3 OTG0 — DWC3 controller (supports USB 3.0 + USB 2.0).
pub const RK3588_USB3_OTG0_BASE: usize = 0xFC00_0000;
/// USB3 OTG1 — DWC3 controller.
pub const RK3588_USB3_OTG1_BASE: usize = 0xFC40_0000;
/// USB2 Host 0 — EHCI controller base.
pub const RK3588_USB2_HOST0_EHCI_BASE: usize = 0xFC80_0000;
/// USB2 Host 0 — OHCI controller base (low-speed/full-speed).
/// NOTE: the OHCI companion is NOT at EHCI+0x4000 — each controller owns a
/// 0x40000 window (mainline rk3588-base.dtsi: ohci@fc840000). The previous
/// value `0xFC80_4000` landed inside the EHCI region; reads there spuriously
/// passed the `HcRevision` check but `HcRhDescriptorA` reported NDP=0, which
/// silently killed the front USB2 ports.
pub const RK3588_USB2_HOST0_OHCI_BASE: usize = 0xFC84_0000;
/// USB2 Host 1 — EHCI controller base.
pub const RK3588_USB2_HOST1_EHCI_BASE: usize = 0xFC88_0000;
/// USB2 Host 1 — OHCI controller base (mainline: ohci@fc8c0000).
pub const RK3588_USB2_HOST1_OHCI_BASE: usize = 0xFC8C_0000;
/// USB3 Host 2 — DWC3/xHCI controller (the BLUE USB3.0 Type-A connector on
/// Orange Pi 5B). `dr_mode=host`, always-on VBUS.
///
/// SuperSpeed-only on RK3588S (corrected 2026-09-25): Rockchip's USB docs
/// state HOST2 has NO USB2 PHY ("USB3.0 HOST2 ... 无法支持 USB2.0（因为没有带
/// USB2.0 PHY）"), and both vendor and mainline DTs give `usb_host2_xhci` only
/// `phys = <&combphy2_psu PHY_TYPE_USB3>` — no usb2-phy entry. Its `SoC` pins
/// are only `USB30_2_SSTX/SSRX`, so a USB2 (LS/FS/HS) device in the blue port
/// never raises PORTSC.CCS on ANY controller and cannot be enumerated. The
/// earlier claim that USB2 devices reach host2 "via the shared u2phy2/u2phy3
/// PHY" was wrong: those PHYs belong to the black-port EHCI/OHCI hosts, and
/// the 2026-06-19 on-board log confirms keyboard-in-blue-port →
/// u2phy2/u2phy3 linestate=0, host2 no-connect. Same conclusion reported
/// under mainline Linux on `OPi5` (forums.gentoo.org viewtopic.php?t=1166163).
/// Keyboards/mice/HS devices (incl. MS2109 UVC dongles) must use the black
/// USB2 ports or the Type-C port.
///
/// 2026-12-07: `SuperSpeed` devices were not seen either — combphy2 was never
/// initialised. `drivers/combphy_rk3588.rs` now brings it up at boot on the
/// 5B (BOARD-UNVERIFIED).
pub const RK3588_USB_HOST2_XHCI_BASE: usize = 0xFCD0_0000;

// ── RK3588 SPI controllers ───────────────────────────────────────────────────
/// SPI2 master controller (RK806 PMIC bus — VDD_GPU/DCDC-REG1 lives here).
pub const RK3588_SPI2_BASE: usize = 0xFEB2_0000;

// ── RK3588 I2S / Audio ──────────────────────────────────────────────────────
// Source: Rockchip RK3588 TRM §12 — I2S/TDM controller.
pub const ENABLE_AUDIO: bool = cfg!(any(
    feature = "audio-rk3588",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
));
/// I2S0 (8ch TDM) controller base.
pub const RK3588_I2S0_BASE: usize = 0xFE47_0000;
/// I2S1 (8ch TDM) controller base — headphone jack on Orange Pi 5 Ultra.
pub const RK3588_I2S1_BASE: usize = 0xFE48_0000;
/// I2S2 (2ch) controller base.
pub const RK3588_I2S2_BASE: usize = 0xFE49_0000;
/// I2S3 (2ch) controller base.
pub const RK3588_I2S3_BASE: usize = 0xFE4A_0000;
/// ES8316 audio codec I2C address (7-bit: 0x11).
pub const ES8316_I2C_ADDR: u8 = 0x11;
// ES8388_I2C_ADDR (0x10) / ES8388_I2C_BUS (6) removed 2026-12-16: the ES8388's
// bus and address are board wiring and come from the board table
// (`crate::boards`, generated from rk3588s-orangepi-5b.dtb `audio-codec@10`
// on i2c@fec80000), read through `audio_es8388::codec_bus()/codec_addr()`.

// ── RK3588 MIPI DSI TX ─────────────────────────────────────────────────────
// Source: Rockchip RK3588 TRM §16.2 — MIPI DSI controller.
pub const ENABLE_MIPI_DSI: bool = cfg!(any(
    feature = "mipi-dsi-tx",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
));
/// MIPI DSI0 controller (Synopsys DW MIPI-DSI host).
pub const RK3588_MIPI_DSI0_BASE: usize = 0xFDE2_0000;
/// MIPI DSI1 controller.
pub const RK3588_MIPI_DSI1_BASE: usize = 0xFDE3_0000;
// D-PHY TX uses RK3588_DPHY_TXRX2_BASE (0xFD84_0000) already defined above.

// ── RK3588 Bluetooth ────────────────────────────────────────────────────────
// BT 5.3 shares the WiFi combo chip; HCI transport is on UART.
pub const ENABLE_BLUETOOTH: bool = cfg!(any(
    feature = "bluetooth-rk3588",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
));
/// UART used for Bluetooth HCI transport (UART4 on Orange Pi 5 Ultra).
pub const RK3588_BT_UART_BASE: usize = 0xFEB5_0000;

pub const ENABLE_TPM_MONOTONIC_BACKEND: bool = cfg!(feature = "monotonic-tpm");
pub const ENABLE_SECURE_ELEMENT_MONOTONIC_BACKEND: bool =
    cfg!(feature = "monotonic-secure-element");
pub const ENABLE_EFUSE_MONOTONIC_BACKEND: bool = cfg!(feature = "monotonic-efuse");

pub const TPM_MONOTONIC_MMIO_BASE: usize = 0x0E00_0000;
pub const SECURE_ELEMENT_MONOTONIC_MMIO_BASE: usize = 0x0E10_0000;
pub const EFUSE_MONOTONIC_MMIO_BASE: usize = 0x0E20_0000;

// ── Cellular modem probe flags ───────────────────────────────────────────────
pub const ENABLE_MODEM_QUECTEL_PROBE: bool = cfg!(feature = "modem-quectel");
pub const ENABLE_MODEM_SIMCOM_PROBE: bool = cfg!(feature = "modem-simcom");
pub const ENABLE_MODEM_GENERIC_AT_PROBE: bool = cfg!(feature = "modem-generic-at");

// Cellular modem UART / GPIO MMIO bases (platform-specific, RK3588 example)
pub const CELLULAR_UART_BASE: usize = 0xFEB5_0000; // RK3588 UART4 — modem AT port
pub const CELLULAR_GPIO_BASE: usize = 0xFEC6_0000; // GPIO5 — PWRKEY / RESET / STATUS

#[derive(Copy, Clone)]
pub struct MemoryRange {
    pub start: usize,
    pub end: usize,
}

impl MemoryRange {
    pub const fn size_bytes(&self) -> usize {
        self.end.saturating_sub(self.start)
    }
}

pub const RAM_RANGE: MemoryRange = MemoryRange {
    start: QEMU_VIRT_RAM_START,
    end: QEMU_VIRT_RAM_END,
};

/// Dynamic heap end, set by `init_dynamic_heap()` at early boot.
/// Defaults to 0 — `heap_range()` falls back to `__heap_end` if not set.
static DYNAMIC_HEAP_END: AtomicUsize = AtomicUsize::new(0);

/// Dynamic RAM end, set by `init_dynamic_heap()` at early boot to track the
/// same RAM detection the heap math uses (DTB or the qemu-hvf 8 GiB
/// fallback). Defaults to 0 — `frame_allocator_range()` falls back to
/// `RAM_RANGE.end` if not set.
static DYNAMIC_RAM_END: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" {
    static __heap_start: u8;
    static __heap_end: u8;
}

/// Detect physical RAM from DTB and set the heap end to 25% of total RAM
/// (at least the linker-script minimum, capped to leave 25% for the page
/// frame allocator).  Must be called before `BOOT_ALLOCATOR.init()`.
pub fn init_dynamic_heap() {
    let heap_start = core::ptr::addr_of!(__heap_start) as usize;
    let linker_end = core::ptr::addr_of!(__heap_end) as usize;

    // Try DTB first, fall back to compile-time RAM constants.
    //
    // Under `qemu-hvf`, the QEMU FDT pointer in x0 is empirically lost
    // somewhere in our boot path (boot log shows `x0 at boot was 0`),
    // so `detect_ram_from_fdt()` returns None and we always fall back.
    // The default `QEMU_VIRT_RAM_SIZE = 4 GiB` then under-sizes the
    // heap relative to the actual `-m 8192` QEMU is launched with.
    // Override the fallback to 8 GiB under qemu-hvf so the heap math
    // (50% fraction × 8 GiB = 4 GiB heap) actually delivers what
    // alt-model packs need.  TCG / real-hardware paths keep the 4 GiB
    // fallback because their fdt parsing works.
    // No-FDT fallback (ram_base, ram_size).  RK3588 boots via U-Boot `go`, which
    // does NOT pass an FDT — x0 holds garbage (observed x0=1, not 0). The pointer
    // is rejected in `boot_set_fdt_ptr` (bounds + magic check), so
    // `detect_ram_from_fdt()` returns None and this fallback is what real hardware
    // uses: DRAM at 0x0 up to the peripheral window at 0xF000_0000 (3.75 GiB low
    // DRAM; high DRAM above 0x1_0000_0000 is left for a later increment).
    #[cfg(feature = "soc-rk3588")]
    let fallback_ram: (usize, usize) = (0x0, 0xF000_0000);
    #[cfg(all(not(feature = "soc-rk3588"), feature = "extended-ram"))]
    let fallback_ram: (usize, usize) = {
        // MoE (2026-11-06): under qemu-hvf the FDT is lost (see below), so
        // NEXUSAI_RAM_GB doubles as the QEMU `-m` size for LLM guests —
        // OLMoE-1B-7B needs -m 12288 for the 4.3 GB pack + KV + scratch.
        // Default (8) keeps the historical 8 GiB fallback byte-identical.
        let gib = crate::kernel::highdram::configured_ram_gib();
        if gib > 8 {
            (QEMU_VIRT_RAM_START, gib << 30)
        } else {
            (QEMU_VIRT_RAM_START, 0x2_0000_0000) // 8 GiB
        }
    };
    #[cfg(all(not(feature = "soc-rk3588"), not(feature = "extended-ram")))]
    let fallback_ram: (usize, usize) = (QEMU_VIRT_RAM_START, QEMU_VIRT_RAM_SIZE);
    let (ram_base, ram_size) =
        crate::kernel::bootinfo::detect_ram_from_fdt().unwrap_or(fallback_ram);

    if ram_size == 0 {
        return; // no RAM info at all — keep linker default
    }

    let ram_end = ram_base.saturating_add(ram_size);
    // Publish ram_end so `frame_allocator_range()` can grow past the
    // compile-time `RAM_RANGE.end` when the runtime RAM size exceeds it.
    // Without this, a heap that legitimately ends at `RAM_RANGE.end` (as
    // qemu-hvf's 50% × 8 GiB math produces) leaves the page-frame
    // allocator with an empty range, starving `nexusai_alloc_frames` and
    // breaking MicroPython GC init.
    DYNAMIC_RAM_END.store(ram_end, Ordering::Release);
    // Heap fraction: 25% by default, raised to 50% under `qemu-hvf`
    // because alt-model packs (Phi-3.5 2.2 GB, Qwen 2.5 2 GB) need a
    // larger contiguous allocation than the default split leaves
    // behind on an 8 GB guest.  Under qemu-hvf the page-frame
    // allocator workload is small (no PCI ECAM probe, fewer drivers
    // active), so giving back 25% to the heap is safe.
    #[cfg(feature = "extended-ram")]
    let target_heap_size = ram_size / 2;
    // rk3588: the heap is the scarce resource — LLM resident packs
    // (~656 MiB for TinyLlama) and the NPU int8 weight-staging cache
    // (~1 GiB, DMA-coherent so it MUST live in u32-addressable low DRAM)
    // both come from it, while the page-frame allocator's real consumers
    // (MicroPython GC = 128 MiB, camera/RKVDEC/GPU buffers, process PTs)
    // total well under 500 MiB.  The old 25% split (~0.94 GiB heap)
    // OOM'd on `llm open` (board-observed 2026-07-04: size=688308736
    // bump=728899584 end=1092423680) and left ~2.5 GiB idle in the frame
    // range.  Target 3/4 of low DRAM and let the explicit ceiling below
    // do the final cap.
    #[cfg(all(not(feature = "extended-ram"), feature = "soc-rk3588"))]
    let target_heap_size = ram_size.saturating_mul(3) / 4;
    #[cfg(all(not(feature = "extended-ram"), not(feature = "soc-rk3588")))]
    let target_heap_size = ram_size / 4;
    let computed_end = heap_start.saturating_add(target_heap_size);
    // Cap so the heap can't consume the entire address space; the
    // page-frame allocator still needs room.  Mirror the heap fraction:
    // 50% headroom for the page frame allocator under qemu-hvf, 25%
    // elsewhere.  rk3588 uses a fixed ceiling instead: heap may grow to
    // RK3588_HEAP_CEILING, leaving [ceiling, 0xE000_0000) to the
    // page-frame allocator and [0xE000_0000, 0xF000_0000) as the scanout
    // FB carve-out (see `frame_allocator_range`).
    #[cfg(feature = "extended-ram")]
    let max_end = ram_base.saturating_add(ram_size / 2);
    #[cfg(all(not(feature = "extended-ram"), feature = "soc-rk3588"))]
    let max_end = RK3588_HEAP_CEILING;
    #[cfg(all(not(feature = "extended-ram"), not(feature = "soc-rk3588")))]
    let max_end = ram_base.saturating_add(ram_size.saturating_mul(3) / 4);
    // Final hard cap: stays inside the MMU's identity-mapped RAM region.
    // The L1 page table's RAM-attributed entries cover:
    //   * default: indices 1..=3 → 1 GiB .. 4 GiB (3 GiB usable past ram_base)
    //   * qemu-hvf: also indices 4..=7 → 4 GiB .. 8 GiB (extended 4 GiB)
    //   * rk3588: indices 0..=2 fully + 3 below 0xF000_0000 → DRAM [0, 3.75 GiB);
    //     [0xF000_0000, 4 GiB) is the peripheral window, mapped *device*.  A heap
    //     allocation that walked there would hit device memory, so the cap is the
    //     DRAM/peripheral boundary, not 4 GiB.
    // Past these, the MMU has no mapping (or a device mapping) so an
    // allocation that walks there trips a stage-1 translation fault.
    // Cap heap_end at the appropriate ceiling so the bump allocator
    // stays inside the mapped region regardless of RAM/heap fraction
    // math.  See `vm.rs:bootstrap_identity_map` for the L1 wiring.
    #[cfg(feature = "soc-rk3588")]
    let mmu_kernel_ram_hard_cap: usize = 0xF000_0000; // RK3588 DRAM/peripheral boundary
    #[cfg(all(not(feature = "soc-rk3588"), feature = "extended-ram"))]
    let mmu_kernel_ram_hard_cap: usize = {
        // MoE (2026-11-06): with NEXUSAI_RAM_GB > 8 the vm map extends to
        // the fitted top (L1 blocks, qemu-hvf variant) — cap at the QEMU
        // RAM top (1 GiB base + fitted size).  Default stays at 8 GiB.
        let gib = crate::kernel::highdram::configured_ram_gib();
        if gib > 8 {
            QEMU_VIRT_RAM_START + (gib << 30)
        } else {
            0x2_0000_0000 // 8 GiB
        }
    };
    #[cfg(all(not(feature = "soc-rk3588"), not(feature = "extended-ram")))]
    let mmu_kernel_ram_hard_cap: usize = 0x1_0000_0000; // 4 GiB
                                                        // Page pool size baked into the image (`make flash PAGE_POOL_MB=<n>`,
                                                        // 2026-12-31): the heap then ends that far under the scanout carve-out,
                                                        // held to the heap ceiling.  Unset or out of range = the split above.
    #[cfg(feature = "soc-rk3588")]
    let computed_end = crate::kernel::mem_pools::heap_end_for_page_pool(
        computed_end as u64,
        VGA_MMIO_BASE as u64,
        RK3588_HEAP_CEILING as u64,
        linker_end as u64,
        option_env!("NEXUSAI_PAGE_POOL_MB").and_then(crate::kernel::mem_pools::parse_pool_mb),
    ) as usize;
    let capped_end = computed_end
        .min(max_end)
        .min(ram_end)
        .min(mmu_kernel_ram_hard_cap);
    // At least as large as the linker minimum
    let final_end = capped_end.max(linker_end);
    // Page-align
    let aligned_end = align_up(final_end, PAGE_SIZE_4K);
    DYNAMIC_HEAP_END.store(aligned_end, Ordering::Release);
}

/// The heap grew into the page pool while running
/// (`resource::resize_page_pool`): keep [`heap_range`] true.
pub fn set_heap_end(end: usize) {
    DYNAMIC_HEAP_END.store(end, Ordering::Release);
}

/// How far the heap may still grow into the page pool: up to the heap
/// ceiling on RK3588, elsewhere as far as the pool's own minimum allows.
pub fn heap_room() -> usize {
    let end = heap_range().end;
    #[cfg(feature = "soc-rk3588")]
    let top = RK3588_HEAP_CEILING;
    #[cfg(not(feature = "soc-rk3588"))]
    let top = usize::MAX;
    top.saturating_sub(end)
}

pub fn heap_range() -> MemoryRange {
    let start = core::ptr::addr_of!(__heap_start) as usize;
    let dynamic = DYNAMIC_HEAP_END.load(Ordering::Acquire);
    let end = if dynamic != 0 {
        dynamic
    } else {
        core::ptr::addr_of!(__heap_end) as usize
    };
    MemoryRange { start, end }
}

const fn align_up(value: usize, align: usize) -> usize {
    // Use wrapping_add to avoid overflow for large values near usize::MAX.
    value.wrapping_add(align - 1) & !(align - 1)
}

pub fn frame_allocator_range() -> MemoryRange {
    let heap = heap_range();
    let dynamic_end = DYNAMIC_RAM_END.load(Ordering::Acquire);
    let end = if dynamic_end > RAM_RANGE.end {
        dynamic_end
    } else {
        RAM_RANGE.end
    };
    // Reserve [VGA_MMIO_BASE, 0xF000_0000) for the native scanout framebuffer so
    // the frame allocator never hands out the region the display controller is
    // actively reading (the cause of the sheared/flickering image). The heap
    // ends well below VGA_MMIO_BASE, so only the frame allocator needs capping.
    #[cfg(feature = "soc-rk3588")]
    let end = end.min(VGA_MMIO_BASE);
    let start = align_up(heap.end, PAGE_SIZE_4K);
    debug_assert!(
        start >= BL31_SECURE_RESERVED_END,
        "frame allocator base overlaps the BL31 secure carve-out (0x0..BL31_SECURE_RESERVED_END)"
    );
    MemoryRange {
        start,
        end: end.max(start),
    }
}

/// Translate a kernel virtual address (EL1) to its physical address.
///
/// Uses the `AT S1E1R` system instruction to ask the MMU to perform a
/// stage-1 EL1 read translation; the result is read from `PAR_EL1`.
/// Returns `None` if the VA is not mapped at EL1 or the translation faults.
///
/// On host / test builds (no real MMU) returns `Some(va)` because the
/// kernel currently runs in an identity-mapped EL1 layout there.
#[cfg(all(target_arch = "aarch64", not(test)))]
pub fn virt_to_phys(va: usize) -> Option<usize> {
    let par: u64;
    unsafe {
        core::arch::asm!(
            "at s1e1r, {va}",
            "isb",
            "mrs {par}, par_el1",
            va = in(reg) va,
            par = out(reg) par,
            options(nostack, preserves_flags),
        );
    }
    // PAR_EL1.F (bit 0) set ⇒ translation faulted.
    if par & 1 != 0 {
        return None;
    }
    // PA[51:12] is at PAR_EL1[51:12]; combine with the page offset from VA.
    let pa = (par & 0x000F_FFFF_FFFF_F000) | ((va as u64) & 0xFFF);
    Some(pa as usize)
}

/// Host/test build: no MMU, identity mapping.
#[cfg(any(not(target_arch = "aarch64"), test))]
pub fn virt_to_phys(va: usize) -> Option<usize> {
    Some(va)
}
