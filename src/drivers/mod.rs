// audio_es8316 is always compiled; its hardware path is gated internally by
// `audio_es8316::ENABLED` (which mirrors `memory::ENABLE_AUDIO`). On boards
// without the codec, the driver functions return `false`/`0`. This lets the
// `_audio` MicroPython FFI link unconditionally.
pub mod audio_es8316;
// audio_es8388 is the Orange Pi 5B codec path (ES8388 on I2C6 @ 0x10). Like
// audio_es8316 it always compiles and is runtime-gated by `ENABLED`
// (= memory::ENABLE_AUDIO); the `audio_out` facade picks the right one per
// board at compile time.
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
#[cfg(any(
    feature = "bluetooth-rk3588",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
pub mod bluetooth_hci;
pub mod camera;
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
pub mod net_virtio;
pub mod npu;
pub mod pci;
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
/// USB gadget descriptors + EP0 decoder for the MTP device (2026-11-16, usb-mtp plan 3).
#[cfg(feature = "usb-mtp")]
pub mod usb_gadget_desc;
#[cfg(any(
    feature = "usb-host",
    feature = "board-orangepi-5-ultra",
    feature = "board-orangepi-ai-station"
))]
pub mod usb_hid;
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
pub mod vop2_planes;
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
pub mod vop2_rk3588;
pub mod vta_insn;
pub mod wdt;
pub mod wifi_rk3588;
