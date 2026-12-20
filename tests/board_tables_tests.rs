//! Host tests for the per-board hardware tables (`src/boards/`, 2026-12-16).
//!
//! The tables are GENERATED from each board's DTB by
//! `tools/gen_board_desc.py` (drift: `make lint-boards`).  These tests pin
//! the other side: that the drivers, now reading the tables, produce the
//! SAME register writes and GPIO levels the hand-coded 5B / 5 Plus code
//! produced before (the constants are copied below from the removed code),
//! and that the BUS_IOC helper of the table module agrees with
//! `drivers/iomux_rk3588.rs`, which the drivers actually use.
//!
//! IOC writes are compared as final register STATE (hiword semantics,
//! applied in order to an all-zero IOC), because the table walks pads in DT
//! order where the old helpers wrote several nibbles in one go.

use std::collections::BTreeMap;

#[path = "../src/boards/mod.rs"]
mod boards;
#[allow(dead_code)]
#[path = "../src/drivers/iomux_rk3588.rs"]
mod iomux_rk3588;

use boards::*;

/// Apply hiword-masked writes (offset from IOC_BASE, value) to a register map.
fn apply(state: &mut BTreeMap<usize, u32>, writes: &[(usize, u32)]) {
    for &(off, val) in writes {
        let mask = val >> 16;
        let r = state.entry(off).or_insert(0);
        *r = (*r & !mask) | (val & mask);
    }
}

/// The IOC state the drivers' `cru_rk3588::apply_pads` produces for `pads`
/// (it calls `iomux_rk3588::set_iomux` per pad and refuses PMU1 pads).
fn pads_state(pads: &[Pad]) -> BTreeMap<usize, u32> {
    let mut s = BTreeMap::new();
    for p in pads {
        assert_ne!(
            p.domain(),
            IocDomain::Pmu1,
            "PMU1 pad {p:?} would be refused"
        );
        for w in iomux_rk3588::iomux_writes(p.bank, p.pin, p.func) {
            if w.0 != 0 {
                apply(&mut s, &[w]);
            }
        }
    }
    s
}

fn literal_state(writes: &[(usize, u32)]) -> BTreeMap<usize, u32> {
    let mut s = BTreeMap::new();
    apply(&mut s, writes);
    s
}

fn gpio(bank: u8, pin: u8, active_low: bool) -> Gpio {
    Gpio::new(bank, pin, active_low)
}

fn has_pad(pads: &[Pad], bank: u8, pin: u8, func: u8) -> bool {
    pads.contains(&Pad::new(bank, pin, func))
}

// ── Orange Pi 5B: the generated table reproduces the pre-table constants ────

#[test]
fn opi5b_hdmi0_matches_pre_table_code() {
    let b = &orangepi_5b::BOARD;
    assert_eq!(b.hdmi_tx.len(), 1, "the 5B has HDMI0 only");
    let tx = b.hdmi_tx(0).expect("hdmi0");
    // configure_hdmi0_tx_pins (pre-table literal writes).
    assert_eq!(
        pads_state(tx.pads),
        literal_state(&[
            (0x8024, 0x00f0_0050),
            (0x808c, 0xf000_5000),
            (0x8090, 0x00ff_0055)
        ])
    );
    // wire_connector_power (5B): GPIO4_B6 (`gpio_rk3588::HDMI_HPD`), muxed by
    // mux_hdmi0_enable_gpio (0x808C 0x0f00_0000), output HIGH.
    let frl = tx.frl_enable.expect("frl-enable supplement");
    assert_eq!((frl.bank, frl.pin), (4, 14));
    assert!(frl.physical(false), "TMDS level must be physical HIGH");
    assert_eq!(
        pads_state(&[frl.pad()]),
        literal_state(&[(0x808c, 0x0f00_0000)])
    );
    assert_eq!(tx.vp, Some(0));
    assert!(b.hdmi_tx(1).is_none());
}

#[test]
fn opi5b_i2c6_devices_match_pre_table_code() {
    let b = &orangepi_5b::BOARD;
    // enable_i2c6m3_pins: GPIO4_B0 / B1 func 9 at BUS_IOC GPIO4B_L.
    let i2c6m3 = literal_state(&[(0x8088, (0xf << 16) | 9), (0x8088, (0xf << 20) | (9 << 4))]);

    let c = b.codec.expect("codec");
    assert_eq!(c.kind, CodecKind::Es8388);
    // memory::ES8388_I2C_BUS / ES8388_I2C_ADDR.
    assert_eq!((c.dev.bus, c.dev.addr), (6, 0x10));
    assert_eq!(pads_state(c.dev.bus_pads), i2c6m3);
    let i2s = c.i2s.expect("i2s link");
    assert_eq!(i2s.base, 0xFE48_0000, "memory::RK3588_I2S1_BASE");

    let t = b.typec.expect("fusb302");
    // typec_fusb302::I2C_BUS / I2C_ADDR; INT_N GPIO0_D3 per its header.
    assert_eq!((t.dev.bus, t.dev.addr), (6, 0x22));
    assert_eq!(t.dev.int, Some(gpio(0, 27, true)));
    assert_eq!(pads_state(t.dev.bus_pads), i2c6m3);

    let r = b.rtc.expect("hym8563");
    // rtc_hym8563_regs::I2C_BUS / I2C_ADDR.
    assert_eq!((r.bus, r.addr), (6, 0x51));
    assert_eq!(pads_state(r.bus_pads), i2c6m3);
}

#[test]
fn opi5b_i2s1_pads_vs_pre_table_code() {
    let i2s = orangepi_5b::BOARD.codec.unwrap().i2s.unwrap();
    // enable_i2s1m0_pins muxed mclk A0, sclk A1, lrck A2, sdo3 B4 to func 3 -
    // the table has the same four ...
    for (pin, name) in [(0, "mclk"), (1, "sclk"), (2, "lrck"), (12, "sdo3")] {
        assert!(has_pad(i2s.pads, 4, pin, 3), "i2s1m0 {name}");
    }
    // ... and sdi1 at GPIO4_A6 (DT `<4 RK_PA6 3>`, vendor DTS `<0x04 0x06
    // 0x03>`).  The pre-table code muxed GPIO4_B6 instead (a misread of the
    // same line), which is the 5B HDMI0 tx_on pin; since 2026-12-16 the
    // driver muxes these table pads (the one intended 5B change).
    assert!(has_pad(i2s.pads, 4, 6, 3));
    assert!(!has_pad(i2s.pads, 4, 14, 3));
    // Register state: the four playback writes of the old helper, plus A6 in
    // GPIO4A_H; GPIO4B_H 0x808C [11:8] (B6, HDMI0 tx_on) is never touched.
    let want = literal_state(&[
        (0x8080, 0x000f_0003), // A0 mclk
        (0x8080, 0x00f0_0030), // A1 sclk
        (0x8080, 0x0f00_0300), // A2 lrck
        (0x8084, 0x0f00_0300), // A6 sdi1
        (0x808C, 0x000f_0003), // B4 sdo3
    ]);
    assert_eq!(pads_state(i2s.pads), want);
    assert_eq!(i2s.tx_route, &[3, 2, 1, 0]);
    assert_eq!(i2s.rx_route, &[1, 3, 2, 0]);
    // 2026-12-16 link fields = the driver's former constants: the card's
    // `bitclock-master`/`frame-master` name the codec (I2S1 slave,
    // CKR_MSS_SLAVE), `rockchip,trcm-sync-tx-only` (CKR_TRCM_TXONLY), and
    // `interrupts = <GIC_SPI 181 ...>` (I2S1_IRQ_ID = 32 + 181 = 213).
    assert_eq!(i2s.clock_master, ClockMaster::Codec);
    assert_eq!(i2s.trcm, Trcm::TxOnly);
    assert_eq!(i2s.irq_spi, Some(181));
    assert_eq!(i2s.gic_irq(), Some(213));
    // The 5B card has no amplifier; hp-det GPIO1_D5 is unchanged.
    let c = orangepi_5b::BOARD.codec.unwrap();
    assert_eq!(c.hp_amp, None);
    assert_eq!(c.hp_det, Some(gpio(1, 29, false)));
}

#[test]
fn opi5b_gmac1_matches_enable_gmac1() {
    let g = orangepi_5b::BOARD.gmac.expect("gmac");
    assert_eq!(g.id, 1);
    assert_eq!(g.phy_mode, "rgmii-rxid");
    // sys_grf GMAC_CON9 TX delay 0x42, RX 0.
    assert_eq!(g.tx_delay, Some(0x42));
    assert_eq!(g.rx_delay, None);
    // enable_gmac1 step 3 (pre-table literal writes).
    assert_eq!(
        pads_state(g.pads),
        literal_state(&[
            (0x8060, (0xFFFF << 16) | 0x1111),
            (0x8064, (0xF0FF << 16) | 0x1011),
            (0x8068, (0xF0FF << 16) | 0x1011),
            (0x806C, (0x00FF << 16) | 0x0011),
            (0x8070, (0xFF00 << 16) | 0x1100),
        ])
    );
    // Step 4: RTL8211F reset GPIO3_B2 (pin 10) active low, 20 ms / 100 ms.
    let phy = g.phy.expect("phy");
    assert_eq!(phy.reset, Some(gpio(3, 10, true)));
    assert_eq!(
        (phy.reset_assert_us, phy.reset_deassert_us),
        (20_000, 100_000)
    );
    assert!(matches!(orangepi_5b::BOARD.ethernet(), Ethernet::Gmac(_)));
}

#[test]
fn opi5b_otg_vbus_matches_usb2phy() {
    let b = &orangepi_5b::BOARD;
    // usb2phy_rk3588::enable_otg_vbus: GPIO3_C0 (`vbus_typec`) high, pad
    // muxed by 0xFD5F_8070 <- 0xF << 16.
    let v = b.usb_vbus[0];
    assert_eq!((v.phy, v.port), (0, UsbPort::Otg));
    assert_eq!(v.supply.enable, gpio(3, 16, false));
    assert!(v.supply.enable.physical(true));
    assert_eq!(
        pads_state(&[v.supply.enable.pad()]),
        literal_state(&[(0x8070, 0xF << 16)])
    );
    assert_eq!(b.typec.unwrap().vbus.unwrap().enable, v.supply.enable);
}

#[test]
fn opi5b_has_no_hdmi_rx_and_one_pcie() {
    let b = &orangepi_5b::BOARD;
    // hdmi_rx_rk3588::probe refused on the S die before the table too.
    assert!(b.hdmi_rx.is_none());
    // pcie2x1l2 + the soldered AP6275P (wifi_rk3588's link check).
    assert_eq!(b.pcie.len(), 1);
    let p = b.pcie(PcieCtl::Pcie2x1l2).unwrap();
    assert_eq!(p.phy, PciePhy::Combo(0));
    assert_eq!(p.endpoint, Some("pci14e4,449d"));
}

// ── Orange Pi 5 Plus: the table reproduces the 2026-12-16 hand-coded values ─

#[test]
fn opi5plus_pcie_matches_pre_table_ports() {
    let b = &orangepi_5_plus::BOARD;
    // pcie_rk3588::PORTS perst + power_on (pre-table literals):
    // (ctl, phy, perst, supply gpio, level written for "on").
    let want = [
        (PcieCtl::Pcie2x1l0, PciePhy::Combo(1), (4, 5), (2, 21), true),
        (
            PcieCtl::Pcie2x1l1,
            PciePhy::Combo(2),
            (3, 11),
            (3, 12),
            false,
        ),
        (
            PcieCtl::Pcie2x1l2,
            PciePhy::Combo(0),
            (4, 2),
            (3, 12),
            false,
        ),
        (PcieCtl::Pcie3x4, PciePhy::Pcie30, (4, 14), (2, 14), true),
    ];
    assert_eq!(b.pcie.len(), want.len());
    for (ctl, phy, perst, sup, on_level) in want {
        let p = b.pcie(ctl).unwrap_or_else(|| panic!("{ctl:?}"));
        assert_eq!(p.phy, phy, "{ctl:?}");
        let g = p.perst.unwrap();
        assert_eq!((g.bank, g.pin), perst, "{ctl:?} perst");
        // PERST# pulse: physically low (in reset) then high (released).
        assert!(
            !g.physical(false) && g.physical(true),
            "{ctl:?} perst levels"
        );
        let s = p.supply.unwrap().enable;
        assert_eq!((s.bank, s.pin), sup, "{ctl:?} supply");
        assert_eq!(s.physical(true), on_level, "{ctl:?} supply level");
    }
    assert!(
        b.pcie(PcieCtl::Pcie3x2).is_none(),
        "pcie3x2 disabled in the DT"
    );
    assert_eq!(b.ethernet(), Ethernet::PcieOnly);
}

#[test]
fn opi5plus_hdmi_tx_matches_pre_table_code() {
    let b = &orangepi_5_plus::BOARD;
    let tx0 = b.hdmi_tx(0).unwrap();
    let tx1 = b.hdmi_tx(1).unwrap();
    assert_eq!(
        pads_state(tx0.pads),
        literal_state(&[
            (0x8024, 0x00f0_0050),
            (0x808c, 0xf000_5000),
            (0x8090, 0x00ff_0055)
        ])
    );
    // configure_hdmi1_tx_pins.
    assert_eq!(
        pads_state(tx1.pads),
        literal_state(&[(0x8024, 0x0f00_0500), (0x8074, 0x0fff_0555)])
    );
    // wire_connector_power (5 Plus): GPIO4_B1 + GPIO4_B2 high after
    // mux_opi5plus_hdmi_tx_on_gpio (0x8088 0x0ff0_0000).
    let f0 = tx0.frl_enable.unwrap();
    let f1 = tx1.frl_enable.unwrap();
    assert_eq!(((f0.bank, f0.pin), (f1.bank, f1.pin)), ((4, 9), (4, 10)));
    assert!(f0.physical(false) && f1.physical(false));
    assert_eq!(
        pads_state(&[f0.pad(), f1.pad()]),
        literal_state(&[(0x8088, 0x0ff0_0000)])
    );
    assert_eq!((tx0.vp, tx1.vp), (Some(0), Some(1)));
}

#[test]
fn opi5plus_hdmi_rx_pads_extend_pre_table_code() {
    let rx = orangepi_5_plus::BOARD.hdmi_rx.unwrap();
    let mut want = literal_state(&[
        // hdmi_rx_rk3588::configure_pins (GPIO3_D1..D4 func 5).
        (0x8078, (0xFFF0 << 16) | 0x5550),
        (0x807C, (0x000F << 16) | 0x0005),
    ]);
    // New with the table: the DT's hdmirx-5v-detection pad GPIO1_C6 -> GPIO.
    apply(&mut want, &[(0x8034, 0x0f00_0000)]);
    assert_eq!(pads_state(rx.pads), want);
    assert_eq!(rx.det_5v, Some(gpio(1, 22, true)));
}

#[test]
fn opi5plus_codec_and_i2c6_pads() {
    let b = &orangepi_5_plus::BOARD;
    let c = b.codec.unwrap();
    assert_eq!(
        (c.kind, c.dev.bus, c.dev.addr),
        (CodecKind::Es8388, 7, 0x11)
    );
    assert_eq!(
        c.i2s.unwrap().base,
        0xFE47_0000,
        "I2S0 (the 5B's I2S1-only driver refused it before 2026-12-16)"
    );
    // The reason the 5B i2c6m3 mux had to be a no-op here: GPIO4_B0 is the
    // USB-C VBUS enable and GPIO4_B1 the HDMI0 tx_on.  The 5 Plus I2C6 pads
    // (i2c6m0) are GPIO0_D0 / GPIO0_C7 - PMU2 domain, never GPIO4_B0/B1.
    let t = b.typec.unwrap();
    assert_eq!(t.vbus.unwrap().enable, gpio(4, 8, false));
    for p in t.dev.bus_pads.iter().chain(b.rtc.unwrap().bus_pads) {
        assert_eq!((p.bank, p.domain()), (0, IocDomain::Pmu2), "{p:?}");
    }
}

/// 5 Plus / 5 Ultra I2S0 link (2026-12-16; rk3588-orangepi-5.dtsi, shared
/// by both): `simple-audio-card,bitclock-master = <&daicpu>` (SoC master),
/// `&i2s0_8ch { rockchip,trcm-sync-tx-only; }`, no route properties,
/// rk3588-base.dtsi `i2s0_8ch: interrupts = <GIC_SPI 180 ...>`.
#[test]
fn opi5plus_and_ultra_i2s0_link_and_amp() {
    for b in [&orangepi_5_plus::BOARD, &orangepi_5_ultra::BOARD] {
        let c = b.codec.unwrap();
        let i2s = c.i2s.unwrap();
        assert_eq!(i2s.base, 0xFE47_0000, "{}", b.name);
        assert_eq!(i2s.clock_master, ClockMaster::Cpu, "{}", b.name);
        assert_eq!(i2s.trcm, Trcm::TxOnly, "{}", b.name);
        assert_eq!(i2s.irq_spi, Some(180), "{}", b.name);
        assert_eq!(i2s.gic_irq(), Some(212), "{}", b.name);
        assert!(i2s.tx_route.is_empty() && i2s.rx_route.is_empty());
        // i2s0 lrck/mclk/sclk/sdo0 GPIO1_C5/C2/C3/C7 func 1, sdi0 GPIO1_D4
        // func 2 (rk3588-base-pinctrl.dtsi i2s0m0 groups).
        for (pin, func) in [(21, 1), (18, 1), (19, 1), (23, 1), (28, 2)] {
            assert!(has_pad(i2s.pads, 1, pin, func), "{} GPIO1 {pin}", b.name);
        }
    }
    // 5 Plus: `routing = "Headphones", "Headphones Amp OUTL", ...` feeds the
    // headphone widget through `headphone_amp`, enable-gpios GPIO3_A7
    // active high (rk3588-orangepi-5-plus.dts).
    let plus = orangepi_5_plus::BOARD.codec.unwrap();
    assert_eq!(plus.hp_amp, Some(gpio(3, 7, false)));
    assert_eq!(plus.hp_det, Some(gpio(1, 27, false)));
    // 5 Ultra: its headphone amp is in `aux-devs` but no route reaches it,
    // so Linux never powers it and the table says None.
    let ultra = orangepi_5_ultra::BOARD.codec.unwrap();
    assert_eq!(ultra.hp_amp, None);
    assert_eq!(ultra.hp_det, Some(gpio(3, 26, false)));
}

/// The `[features]` array of one Cargo feature, read from Cargo.toml (the
/// file Cargo itself reads, so the test cannot drift from the build).
/// Handles one-line and multi-line arrays; comments after `]` ignored.
fn cargo_feature(name: &str) -> Vec<String> {
    let toml = include_str!("../Cargo.toml");
    let features = toml
        .split("\n[features]\n")
        .nth(1)
        .expect("[features] section");
    let features = features.split("\n[").next().unwrap();
    let head = format!("\n{name} = [");
    let start = features
        .find(&head)
        .unwrap_or_else(|| panic!("feature {name} not in Cargo.toml"))
        + head.len();
    let body = &features[start..];
    let body = &body[..body.find(']').expect("closing ]")];
    body.split(',')
        .map(|s| {
            // Drop a `# comment` on a continuation line, then the quotes.
            let s = s.split('#').next().unwrap_or("").trim();
            s.trim_matches('"').to_string()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

/// 2026-12-16: the `audio_out` facade picks the codec driver by the CODEC
/// feature, so each board bundle must carry exactly the codec feature its
/// table's `compatible` names (the plain Orange Pi 5 has no bundle yet).
#[test]
fn codec_feature_matches_board_table() {
    let codec_feature = |compatible: &str| match compatible {
        "everest,es8388" => "codec-es8388",
        "everest,es8316" => "codec-es8316",
        other => panic!("no codec feature for {other}"),
    };
    for (bundle, b) in [
        ("board-orangepi-5b", &orangepi_5b::BOARD),
        ("board-orangepi-5-plus", &orangepi_5_plus::BOARD),
        ("board-orangepi-5-ultra", &orangepi_5_ultra::BOARD),
        ("board-orangepi-ai-station", &orangepi_ai_station::BOARD),
    ] {
        let feats = cargo_feature(bundle);
        let codecs: Vec<&String> = feats.iter().filter(|f| f.starts_with("codec-")).collect();
        let c = b
            .codec
            .unwrap_or_else(|| panic!("{bundle}: table has no codec"));
        assert_eq!(
            codecs,
            vec![codec_feature(c.compatible)],
            "{bundle}: codec feature vs table compatible {}",
            c.compatible
        );
        // The kind the drivers match on agrees with the compatible.
        let kind = match c.compatible {
            "everest,es8388" => CodecKind::Es8388,
            _ => CodecKind::Es8316,
        };
        assert_eq!(c.kind, kind, "{bundle}");
    }
    // Both codec features carry the audio path (memory::ENABLE_AUDIO).
    for f in ["codec-es8388", "codec-es8316"] {
        assert_eq!(cargo_feature(f), vec!["audio-rk3588".to_string()], "{f}");
    }
    // audio_es8388 programs trcm tx-only alone (`ckr_value` refuses the other
    // two modes), so no ES8388 table - the plain Orange Pi 5 included - may
    // name another.
    for b in ALL {
        let Some(c) = b.codec.filter(|c| c.kind == CodecKind::Es8388) else {
            continue;
        };
        let trcm = c.i2s.expect("ES8388 without an I2S link").trcm;
        assert_ne!(trcm, Trcm::RxOnly, "{}", b.name);
        assert_ne!(trcm, Trcm::Independent, "{}", b.name);
    }
}

// ── 5 Ultra / AI Station / no board ──────────────────────────────────────────

#[test]
fn opi5ultra_has_hdmi1_only_and_no_receiver() {
    let b = &orangepi_5_ultra::BOARD;
    assert!(b.hdmi_tx(0).is_none(), "HDMI0 disabled in the Ultra DT");
    let tx1 = b.hdmi_tx(1).unwrap();
    assert!(
        tx1.frl_enable.is_none(),
        "no frl-enable-gpios known for the Ultra"
    );
    // hdmim1_tx1_cec on GPIO2_C4 func 4 (the 5 Plus uses hdmim2 GPIO3_C4).
    assert!(has_pad(tx1.pads, 2, 20, 4));
    assert!(b.hdmi_rx.is_none());
    let c = b.codec.unwrap();
    assert_eq!((c.dev.bus, c.dev.addr), (7, 0x11));
}

#[test]
fn ai_station_hand_table_reproduces_pre_table_values() {
    let b = &orangepi_ai_station::BOARD;
    assert!(matches!(b.source, Source::HandWritten { .. }));
    let tx = b.hdmi_tx(0).unwrap();
    assert_eq!(
        pads_state(tx.pads),
        literal_state(&[
            (0x8024, 0x00f0_0050),
            (0x808c, 0xf000_5000),
            (0x8090, 0x00ff_0055)
        ])
    );
    assert!(tx.frl_enable.is_none(), "wire_connector_power was a no-op");
    assert!(b.hdmi_rx.is_none());
    // audio_out facade: ES8316 on I2C1 @ 0x11, I2S1.
    let c = b.codec.unwrap();
    assert_eq!(
        (c.kind, c.dev.bus, c.dev.addr),
        (CodecKind::Es8316, 1, 0x11)
    );
    assert_eq!(c.i2s.unwrap().base, 0xFE48_0000);
    // The values audio_es8316 used (it reads none of them): CPU master,
    // independent TX/RX clocks, no live-playback interrupt, no amp line.
    let i2s = c.i2s.unwrap();
    assert_eq!(
        (i2s.clock_master, i2s.trcm, i2s.irq_spi),
        (ClockMaster::Cpu, Trcm::Independent, None)
    );
    assert_eq!(c.hp_amp, None);
    assert!(b.pcie.is_empty() && b.typec.is_none() && b.rtc.is_none() && b.gmac.is_none());
}

#[test]
fn host_build_selects_no_board() {
    // No board feature on the host: every driver path skips.
    let b = current();
    assert_eq!(*b, NONE);
    assert!(b.hdmi_tx.is_empty() && b.pcie.is_empty() && b.codec.is_none());
    assert_eq!(b.ethernet(), Ethernet::None);
}

// ── table-wide checks ────────────────────────────────────────────────────────

#[test]
fn bus_ioc_iomux_agrees_with_iomux_rk3588() {
    for bank in 1..=4u8 {
        for pin in 0..=31u8 {
            for func in 0..=15u8 {
                let ours = bus_ioc_iomux(bank, pin, func).expect("bank 1-4");
                let theirs = iomux_rk3588::iomux_writes(bank, pin, func);
                assert_eq!([ours, (0, 0)], theirs, "GPIO{bank} pin {pin} func {func}");
                // The formula as written in the task: 0x8000 + bank*0x20 +
                // port*8 + (pin%8 >= 4 ? 4 : 0), field (pin%4)*4.
                let port = usize::from(pin / 8);
                let hi = if pin % 8 >= 4 { 4 } else { 0 };
                assert_eq!(ours.0, 0x8000 + usize::from(bank) * 0x20 + port * 8 + hi);
            }
        }
    }
    // The board-verified skeleton `board_hdmi0_enable` address for the 5B
    // tx_on pad (GPIO4_B6 -> GPIO): 0xFD5F808C, nibble [11:8].
    let (off, val) = orangepi_5b::BOARD.hdmi_tx[0]
        .frl_enable
        .unwrap()
        .pad()
        .bus_ioc()
        .unwrap();
    assert_eq!((IOC_BASE + off, val), (0xFD5F_808C, 0x0f00_0000));
    // GPIO0 is the PMU IOC: no BUS_IOC write, classified instead.
    assert_eq!(Pad::new(0, 20, 9).bus_ioc(), None);
    assert_eq!(bus_ioc_iomux(0, 20, 9), None);
    assert_eq!(ioc_domain(0, 11), IocDomain::Pmu1);
    assert_eq!(ioc_domain(0, 12), IocDomain::Pmu2);
    assert_eq!(ioc_domain(1, 0), IocDomain::Bus);
    // iomux_rk3588 also refuses PMU1 (A0..B3).
    assert_eq!(iomux_rk3588::iomux_writes(0, 11, 1), [(0, 0), (0, 0)]);
    assert_eq!(bus_ioc_iomux(5, 0, 0), None);
    assert_eq!(bus_ioc_iomux(1, 32, 0), None);
}

/// Every pad and GPIO line a table names, with the function it needs.
fn claims(b: &Board) -> Vec<(Pad, String)> {
    let mut v: Vec<(Pad, String)> = Vec::new();
    let mut pads = |ps: &[Pad], what: &str| {
        for p in ps {
            v.push((*p, what.to_string()));
        }
    };
    for t in b.hdmi_tx {
        pads(t.pads, "hdmi_tx");
    }
    if let Some(rx) = b.hdmi_rx {
        pads(rx.pads, "hdmi_rx");
    }
    if let Some(c) = b.codec {
        pads(c.dev.bus_pads, "codec i2c");
        if let Some(i) = c.i2s {
            pads(i.pads, "i2s");
        }
    }
    if let Some(t) = b.typec {
        pads(t.dev.bus_pads, "typec i2c");
    }
    if let Some(r) = b.rtc {
        pads(r.bus_pads, "rtc i2c");
    }
    if let Some(v) = b.vdd_npu {
        pads(v.bus_pads, "vdd_npu i2c");
    }
    if let Some(g) = b.gmac {
        pads(g.pads, "gmac");
    }
    let mut lines: Vec<(Gpio, &str)> = Vec::new();
    for t in b.hdmi_tx {
        lines.extend(t.frl_enable.map(|g| (g, "frl")));
    }
    for p in b.pcie {
        lines.extend(p.perst.map(|g| (g, "perst")));
        lines.extend(p.supply.map(|r| (r.enable, "pcie supply")));
    }
    if let Some(t) = b.typec {
        lines.extend(t.vbus.map(|r| (r.enable, "typec vbus")));
    }
    for u in b.usb_vbus {
        lines.push((u.supply.enable, "usb vbus"));
    }
    if let Some(g) = b.gmac.and_then(|g| g.phy).and_then(|p| p.reset) {
        lines.push((g, "phy reset"));
    }
    if let Some(c) = b.codec {
        lines.extend(c.hp_det.map(|g| (g, "hp det")));
        lines.extend(c.hp_amp.map(|g| (g, "hp amp")));
    }
    for (g, what) in lines {
        v.push((g.pad(), what.to_string()));
    }
    v
}

#[test]
fn no_pad_is_claimed_with_two_functions() {
    for b in ALL {
        let mut seen: BTreeMap<(u8, u8), (u8, String)> = BTreeMap::new();
        for (p, what) in claims(b) {
            assert!(
                p.bank <= 4 && p.pin <= 31 && p.func <= 15,
                "{}: {p:?}",
                b.name
            );
            if let Some((func, first)) = seen.get(&(p.bank, p.pin)) {
                assert_eq!(
                    *func, p.func,
                    "{}: GPIO{}_{} claimed by {first} (func {func}) and {what} (func {})",
                    b.name, p.bank, p.pin, p.func
                );
            } else {
                seen.insert((p.bank, p.pin), (p.func, what));
            }
        }
    }
}

#[test]
fn generated_tables_name_their_dtb_and_hash() {
    use sha2::{Digest, Sha256};
    let mut names = Vec::new();
    for b in ALL {
        names.push(b.name);
        if let Source::Dtb { file, sha256 } = b.source {
            let path = format!("{}/assets/boards/{file}", env!("CARGO_MANIFEST_DIR"));
            let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
            let hex: String = Sha256::digest(&data)
                .iter()
                .map(|x| format!("{x:02x}"))
                .collect();
            assert_eq!(hex, sha256, "{file} changed: run `make gen-boards`");
        }
    }
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), ALL.len(), "board names must be unique");
}

/// 2026-12-17: the NPU rail is NOT on the same bus on every board.  The
/// driver hard-coded the 5B's I2C2 and never reached the 5 Plus buck.
#[test]
fn vdd_npu_rail_bus_per_board() {
    let i2c2 = [Pad::new(0, 15, 9), Pad::new(0, 16, 9)]; // GPIO0_B7/C0 i2c2m0
    let i2c1 = [Pad::new(0, 28, 9), Pad::new(0, 29, 9)]; // GPIO0_D4/D5 i2c1m2
    for (b, bus, pads) in [
        (&orangepi_5b::BOARD, 2, &i2c2),
        (&orangepi_5::BOARD, 2, &i2c2),
        (&orangepi_ai_station::BOARD, 2, &i2c2),
        (&orangepi_5_plus::BOARD, 1, &i2c1),
        (&orangepi_5_ultra::BOARD, 1, &i2c1),
    ] {
        let v = b.vdd_npu.unwrap_or_else(|| panic!("{}: vdd_npu", b.name));
        assert_eq!((v.bus, v.addr), (bus, 0x42), "{}", b.name);
        assert_eq!(v.bus_pads, &pads[..], "{}", b.name);
        // Both pads are PMU2-domain GPIO0 pads the IOC helper can mux.
        assert!(v.bus_pads.iter().all(|p| p.domain() == IocDomain::Pmu2));
    }
    assert_eq!(NONE.vdd_npu, None);
}
