// HAND-WRITTEN (2026-12-16) - not generated, not drift-checked.
//
// The Orange Pi AI Station has no mainline Linux device tree (none in
// arch/arm64/boot/dts/rockchip/ as of the 7.0.7 tree the other tables come
// from), so `tools/gen_board_desc.py` cannot produce this table.  It
// REPRODUCES what the drivers did on `board-orangepi-ai-station` before the
// board tables existed - nothing more, nothing new:
//   * HDMI0 pads: `cru_rk3588::configure_hdmi0_tx_pins` wrote GPIO1_A5 and
//     GPIO4_B7 / C0 / C1 to func 5 on every RK3588 board (0x8024 0x00f0_0050,
//     0x808C 0xf000_5000, 0x8090 0x00ff_0055);
//   * no HDMI TX enable / frl GPIO: `hdmi_hotplug_rk3588::wire_connector_power`
//     was a no-op here;
//   * codec: the `audio_out` facade used the ES8316 driver on I2C1 @ 0x11
//     (`audio_es8316::AudioDevice::new(RK3588_I2S1_BASE, 1)`,
//     `memory::ES8316_I2C_ADDR`), which muxes no pads;
//   * HDMI RX refused (`hdmi_rx_rk3588::probe` returned false under
//     `display-native-rk3588s`); no PCIe, Type-C, RTC, Wi-Fi/BT GPIO or GMAC
//     facts existed in the code for this board;
//   * NPU rail (added 2026-12-17 with the `vdd_npu` field):
//     `cru_rk3588::npu_rail_set_uv` wrote the RK8602 at I2C2 0x42 on every
//     board, muxing GPIO0_B7 / GPIO0_C0 to func 9 (`enable_i2c2_pins`) -
//     the same entry, so this board behaves as it did.
// Replace this file with a generated one the day a DT for the board exists.

use super::*;

/// Orange Pi AI Station (RK3588S), hand-written from pre-table driver values.
pub static BOARD: Board = Board {
    name: "orangepi-ai-station",
    model: "Orange Pi AI Station",
    compatible: "",
    source: Source::HandWritten {
        from: "driver constants before 2026-12-16 (no mainline DT)",
    },
    hdmi_tx: &[HdmiTx {
        id: 0,
        // Same groups as mainline hdmim0_tx0_{cec,hpd,scl,sda}.
        pads: &[
            Pad::new(4, 17, 5), // GPIO4_C1 cec
            Pad::new(1, 5, 5),  // GPIO1_A5 hpd
            Pad::new(4, 15, 5), // GPIO4_B7 scl
            Pad::new(4, 16, 5), // GPIO4_C0 sda
        ],
        // Not known: the code never drove one on this board.
        frl_enable: None,
        // Not stated by the pre-table code in a board-specific place.
        vp: None,
    }],
    hdmi_rx: None,
    pcie: &[],
    codec: Some(Codec {
        kind: CodecKind::Es8316,
        compatible: "everest,es8316",
        dev: I2cDev {
            bus: 1,
            // The ES8316 path never muxed I2C1 (firmware-routed or absent).
            bus_pads: &[],
            addr: 0x11,
            int: None,
        },
        i2s: Some(I2sLink {
            base: 0xFE48_0000,
            pads: &[],
            tx_route: &[],
            rx_route: &[],
            // `audio_es8316` writes I2S_CKR MSS = master and no TRCM bits
            // (`CKR_MSS_MASTER | CKR_CKP_NORMAL`), and never enables an
            // I2S interrupt: the values that driver used, nothing more.
            clock_master: ClockMaster::Cpu,
            trcm: Trcm::Independent,
            irq_spi: None,
        }),
        hp_det: None,
        // The ES8316 path drives no amplifier enable.
        hp_amp: None,
    }),
    typec: None,
    rtc: None,
    vdd_npu: Some(I2cDev {
        bus: 2,
        bus_pads: &[
            Pad::new(0, 15, 9), // GPIO0_B7 i2c2 scl (pre-table enable_i2c2_pins)
            Pad::new(0, 16, 9), // GPIO0_C0 i2c2 sda
        ],
        addr: 0x42,
        int: None,
    }),
    wlan_rfkill: None,
    bluetooth: None,
    gmac: None,
    usb_vbus: &[],
};
