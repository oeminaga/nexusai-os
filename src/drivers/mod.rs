// audio_es8316 is always compiled; its hardware path is gated internally by
// `audio_es8316::ENABLED` (which mirrors `memory::ENABLE_AUDIO`). On boards
// without the codec, the driver functions return `false`/`0`. This lets the
// `_audio` MicroPython FFI link unconditionally.
pub mod audio_es8316;
// audio_es8388 is the ES8388 codec path (2026-12-16: every board whose table
// names one - 5B I2C6 @ 0x10 on I2S1, 5 Plus / 5 Ultra I2C7 @ 0x11 on I2S0).
// Like audio_es8316 it always compiles and is runtime-gated by `ENABLED`
// (= memory::ENABLE_AUDIO); the `audio_out` facade picks the right one at
// compile time by the codec feature (`codec-es8388`).
pub mod audio_es8388;
// I2S1 audio-clock bring-up helper kept out of cru_rk3588.rs (which carries the
// user's uncommitted work); fold back into cru_rk3588.rs at a later merge.
#[cfg(feature = "blk-tf-sdmmc")]
pub mod blk_dwmmc;
#[cfg(feature = "blk-emmc")]
pub mod blk_emmc;
#[cfg(feature = "blk-nvme-m2")]
pub mod blk_nvme;
#[cfg(feature = "blk-tf-sdmmc")]
pub mod blk_sdmmc;
pub mod blk_virtio;
/// USB Bluetooth controller transport over the xHCI hub path
/// (`usb_xhci_tree.rs`); board-unverified (see the module).
#[cfg(feature = "bt-usb")]
pub mod bt_usb;
/// Embedded linux-firmware rtl_bt/rtl8852bu_fw.bin when staged (build.rs).
#[cfg(feature = "bt-usb")]
pub mod rtl_bt_blob {
    include!(concat!(env!("OUT_DIR"), "/rtl_bt_blob.rs"));
}
pub mod camera;
pub mod carried_keys;
pub mod cellular_modem;
/// Combo PHY 2 in USB3 mode: the blue USB 3.0 port of the Orange Pi 5/5B.
pub mod combphy_rk3588;
#[cfg(any(
    feature = "audio-rk3588",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
pub mod cru_audio_rk3588;
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station",
    feature = "soc-rk3588",
    feature = "gpu-mali-rk3588"
))]
pub mod cru_rk3588;
pub mod display_native;
pub mod display_rk3588;
pub mod display_rpi;
pub mod display_ti_am62x;
pub mod display_virtio_gpu;
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
pub mod dw_hdmi_qp_rk3588;
/// DWC3 device-mode vocabulary + EP0 machine, pure (2026-11-16, plan 3 Task 5).
#[cfg(feature = "usb-mtp")]
pub mod dwc3_gadget_proto;
/// Pure leaf (EDID mode list + output mode choice) — host-testable.
pub mod edid_modes;
/// FUSB302 Type-C register map + pure decode (2026-11-16, usb-mtp plan 3).
#[cfg(feature = "usb-mtp")]
pub mod fusb302_logic;
pub mod gic;
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
pub mod gpio_rk3588;
#[cfg(feature = "gpu-mali-rk3588")]
pub mod gpu_mali_g610;
pub mod hantro_jpeg;
/// Second HDMI output (HDMI TX1 + HDPTX1, VP1 clone of the console plane) on
/// the Orange Pi 5 Plus (2026-12-16, BOARD-UNVERIFIED).
#[cfg(all(feature = "board-orangepi-5-plus", feature = "soc-rk3588"))]
pub mod hdmi1_rk3588;
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
pub mod hdmi_hotplug_rk3588;
/// Pure leaf (HPD level decode) — no MMIO, no feature gate, host-testable.
pub mod hdmi_hpd_level;
#[cfg(all(feature = "hdmi-rx", feature = "rga-2d", feature = "soc-rk3588"))]
pub mod hdmi_rx_hotplug_rk3588;
#[cfg(all(feature = "hdmi-rx", feature = "soc-rk3588"))]
pub mod hdmi_rx_rk3588;
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
pub mod hdptx_rk3588;
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
pub mod hdptx_rk3588_seq;
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station",
    feature = "rtc-hym8563"
))]
pub mod i2c_rk3588;
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station",
    feature = "soc-rk3588",
    feature = "gpu-mali-rk3588"
))]
pub mod iomux_rk3588;
/// RK3588 hardware JPEG decoder (camera MJPEG frames), 2026-12-07.
pub mod jpegd_rk3588;
pub mod key_char;
pub mod key_repeat;
#[cfg(feature = "gpu-mali-rk3588")]
pub mod mali;
#[cfg(any(feature = "camera-rk3588", feature = "camera-rk3588s"))]
pub mod mipi_csi_rk3588;
#[cfg(any(
    feature = "mipi-dsi-tx",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
pub mod mipi_dsi_rk3588;
#[cfg(feature = "net-gmac-rk3588")]
pub mod net_gmac_rk3588;
#[cfg(feature = "net-m2-pcie-gbe")]
pub mod net_m2_pcie_gbe;
/// Orange Pi 5 Plus RTL8125B 2.5GbE (both RJ45 ports, PCIe).
#[cfg(feature = "board-orangepi-5-plus")]
pub mod net_rtl8125;
pub mod net_virtio;
/// Pure leaf (2026-12-18): RK3588 memory-bus priority table and the rule for
/// values held during a local inference - host-testable.
pub mod noc_qos;
/// MMIO side of `noc_qos` (console `qos`).
#[cfg(feature = "soc-rk3588")]
pub mod noc_qos_rk3588;
pub mod npu;
pub mod pci;
/// Orange Pi 5 Plus PCIe 2.0 x1 root complexes (Wi-Fi, two RTL8125B).
#[cfg(feature = "board-orangepi-5-plus")]
pub mod pcie_rk3588;
/// RTL8852B firmware elements (BB/RF/NCTL/TX-power tables in rtw8852b_fw-2.bin).
#[cfg(feature = "wifi-rtl8852be")]
pub mod rtw8852b_elm;
/// RTL8852BE Wi-Fi firmware/eFuse pure helpers (host-tested).
#[cfg(feature = "wifi-rtl8852be")]
pub mod rtw8852b_fw;
/// RTL8852B MAC init after firmware download (DLE/HFC SCC, DMAC/CMAC, port).
#[cfg(feature = "wifi-rtl8852be")]
pub mod rtw8852b_mac;
/// RTL8852B BB/RF init and channel switch.
#[cfg(feature = "wifi-rtl8852be")]
pub mod rtw8852b_phy;
/// RTL8852B RF calibration (rck, dack, rx_dck, iqk; dpk/tssi off).
#[cfg(feature = "wifi-rtl8852be")]
pub mod rtw8852b_rfk;
/// RTL8852B RFK register tables generated from rtw8852b_rfk_table.c.
#[cfg(feature = "wifi-rtl8852be")]
pub mod rtw8852b_rfk_table;
/// RTL8852B TX power by rate and regulatory limit (firmware tables, eFuse
/// country).
#[cfg(feature = "wifi-rtl8852be")]
pub mod rtw8852b_txpwr;
/// Io / H2c traits shared by the RTL8852B MAC/PHY/RFK port.
#[cfg(feature = "wifi-rtl8852be")]
pub mod rtw89_io;
/// rtw89 register constants generated from reg.h (tools/rtw89_tables_to_rust.py).
#[cfg(feature = "wifi-rtl8852be")]
pub mod rtw89_reg;
/// rtw89 per-station RA / CMAC / BA CAM commands (pure).
#[cfg(feature = "wifi-rtl8852be")]
pub mod rtw89_sta;
/// Pure leaf (2026-12-18): drawing rules of the extended display on the
/// second HDMI output — host-testable.
pub mod screen2_surface;
/// Embedded rtw89/rtw8852b_fw-2.bin when staged (build.rs).
#[cfg(feature = "wifi-rtl8852be")]
pub mod rtw8852b_blob {
    include!(concat!(env!("OUT_DIR"), "/rtw8852b_blob.rs"));
}
#[cfg(feature = "rga-2d")]
pub mod rga_rk3588;
pub mod rk806;
pub mod rknpu;
#[cfg(feature = "rkvdec")]
pub mod rkvdec;
/// Orange Pi 5B HYM8563 RTC on I2C6 (UCF TIME-001).
#[cfg(feature = "rtc-hym8563")]
pub mod rtc_hym8563;
#[cfg(feature = "rtc-hym8563")]
pub mod rtc_hym8563_regs;
/// QEMU virt PL031 RTC (UCF TIME-001) — every non-board build.
#[cfg(not(any(
    feature = "soc-rk3588",
    feature = "board-raspberry-pi",
    feature = "board-ti-am62x",
    feature = "board-arduino-ventuno-q"
)))]
pub mod rtc_pl031;
/// Second PL011 of QEMU `virt`: the bench transport of the safety link.
#[cfg(any(
    feature = "safety-link-qemu",
    feature = "sensor-uart-qemu",
    feature = "group-peer-qemu"
))]
pub mod safety_uart;
pub mod scmi_msg;
// SCMI clock requests to BL31: 5 Plus only (vendor SPL -> our BL31, no first
// stage to program the secure CRU) — see the module header.
#[cfg(all(
    feature = "soc-rk3588",
    feature = "board-orangepi-5-plus",
    not(feature = "board-orangepi-5b")
))]
pub mod scmi_rk3588;
pub mod sd_math;
#[cfg(feature = "blk-spi-flash")]
pub mod spi_flash;
pub mod spi_rk3588;
pub mod timer;
#[cfg(feature = "soc-rk3588")]
pub mod trng_rk3588;
/// FUSB302 on I2C6 (Orange Pi 5B OTG0 USB-C), polled by usb_role_svc.
#[cfg(all(feature = "usb-mtp", feature = "board-orangepi-5b"))]
pub mod typec_fusb302;
pub mod uart;
/// Header UARTs of the RK3588 (DesignWare APB UART, polled) behind `hw_bus`.
#[cfg(all(target_os = "none", feature = "board-orangepi-5b"))]
pub mod uart_dw;
#[cfg(any(
    feature = "usb-host",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
pub mod usb2phy_rk3588;
#[cfg(any(
    feature = "usb-host",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
pub mod usb_dwc3;
/// DWC3 OTG0 device-mode driver: the MTP gadget (2026-11-16, plan 3 Task 5),
/// board-only; `start` is gated on `NEXUSAI_USB_GADGET=1` (ruling R4).
#[cfg(all(feature = "usb-mtp", feature = "board-orangepi-5b"))]
pub mod usb_dwc3_gadget;
/// EHCI High Speed host for a UVC camera on a Type-A port (2026-12-07).
#[cfg(any(
    feature = "usb-host",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
pub mod usb_ehci;
/// When a port whose device does not enumerate is tried again (pure).
pub mod usb_enum_retry;
/// USB gadget descriptors + EP0 decoder for the MTP device (2026-11-16, usb-mtp plan 3).
#[cfg(feature = "usb-mtp")]
pub mod usb_gadget_desc;
#[cfg(any(
    feature = "usb-host",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
pub mod usb_hid;
/// Hub class requests and device-behind-a-hub slot contexts (pure).
pub mod usb_hub_logic;
#[cfg(any(
    feature = "usb-host",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
pub mod usb_ohci;
#[cfg(feature = "usb-uvc")]
pub mod usb_uvc;
#[cfg(any(
    feature = "usb-host",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
pub mod usb_xhci;
pub mod vga;
pub mod vga_scanout;
#[cfg(all(feature = "hdmi-rx", feature = "rga-2d", feature = "soc-rk3588"))]
pub mod video_source;
pub mod virtio_input;
/// Pure VOP2 overlay-routing planner (2026-12-16, HDMI1 mirror on the
/// Orange Pi 5 Plus) — no MMIO, host-tested.
pub mod vop2_mix_plan;
pub mod vop2_planes;
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
pub mod vop2_rk3588;
pub mod vta_insn;
pub mod wdt;
/// 802.11 frame builders/parsers + station state machine (pure) and the
/// Wi-Fi NIC wrapper for the net stack (2026-12-16).
/// WPA3/PMF key functions (KDF-SHA256, AES-CMAC, BIP, IGTK KDE; pure).
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_crypto;
/// WPA2/3-Enterprise EAP peer: EAP-TLS and PEAPv0-MSCHAPv2 (pure,
/// 2026-12-17).
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_eap;
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_frame;
/// HT/VHT/HE elements and channel width selection (pure).
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_ht;
/// MSCHAPv2 (RFC 2759 / RFC 3079) for PEAP (pure).
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_mschapv2;
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_net;
pub mod wifi_rk3588;
/// Orange Pi 5 Plus RTL8852BE Wi-Fi (PCIe, pcie2x1l0).
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_rtl8852be;
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_rtl8852be_fwdl;
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_rtl8852be_radio;
/// SAE (WPA3-Personal, P-256, hunting-and-pecking + hash-to-element) and
/// OWE (Enhanced Open) key exchange (pure).
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_sae;
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_sta;
/// TLS 1.2 client for the 802.1X exchange ONLY (pure; the kernel's TLS
/// stays `kernel::tls_client`, TLS 1.3 + PQ).
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_tls12;
/// Join trace ring for `wifi trace` (pure leaf, 2026-12-19).
#[cfg(feature = "wifi-rtl8852be")]
pub mod wifi_trace;
/// WPA2 software CCMP + EAPOL-Key MIC + AES key unwrap (pure).
#[cfg(feature = "wifi-rtl8852be")]
pub mod wpa2_ccmp;
