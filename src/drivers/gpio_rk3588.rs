/// RK3588 GPIO controller driver
///
/// The RK3588 has 5 GPIO banks (GPIO0–GPIO4), each with up to 32 pins
/// organized into groups A–D (8 pins per group).
///
/// Each bank is memory-mapped at a fixed MMIO base address.  Pins can be
/// configured as input, output, or alternate function.  This driver supports
/// basic digital I/O and interrupt detection (edge/level).
///
/// Register layout follows the Rockchip RK3588 TRM §20 (GPIO).
///
/// Only enabled when `display-native-rk3588`, `display-native-rk3588s`,
/// `wifi-rk3588`, or `board-orangepi-*` features are active.

// ── GPIO bank base addresses (RK3588 TRM Table 2-1) ─────────────────────────

const GPIO0_BASE: usize = 0xFD8A_0000;
const GPIO1_BASE: usize = 0xFEC2_0000;
const GPIO2_BASE: usize = 0xFEC3_0000;
const GPIO3_BASE: usize = 0xFEC4_0000;
const GPIO4_BASE: usize = 0xFEC5_0000;

const GPIO_BANKS: [usize; 5] = [GPIO0_BASE, GPIO1_BASE, GPIO2_BASE, GPIO3_BASE, GPIO4_BASE];

// ── GPIO register offsets (per bank) ─────────────────────────────────────────

/// Data register (read: pin level, write: output level).
const GPIO_SWPORT_DR_L: usize = 0x0000; // bits [15:0] for pins 0–15
const GPIO_SWPORT_DR_H: usize = 0x0004; // bits [15:0] for pins 16–31
/// Data direction: 0 = input, 1 = output.
const GPIO_SWPORT_DDR_L: usize = 0x0008;
const GPIO_SWPORT_DDR_H: usize = 0x000C;
/// External port value (read-only, actual pin level).
const GPIO_EXT_PORT: usize = 0x0070;
/// Interrupt enable.
const GPIO_INT_EN_L: usize = 0x0010;
const GPIO_INT_EN_H: usize = 0x0014;
/// Interrupt mask (0 = unmasked).
const GPIO_INT_MASK_L: usize = 0x0018;
const GPIO_INT_MASK_H: usize = 0x001C;
/// Interrupt type: 0 = level, 1 = edge.
const GPIO_INT_TYPE_L: usize = 0x0020;
const GPIO_INT_TYPE_H: usize = 0x0024;
/// Interrupt polarity: 0 = active-low / falling, 1 = active-high / rising.
const GPIO_INT_POLARITY_L: usize = 0x0028;
const GPIO_INT_POLARITY_H: usize = 0x002C;
/// Interrupt status (read-only, set bits indicate pending IRQ).
const GPIO_INT_STATUS: usize = 0x0050;
/// End-of-interrupt (write-1-to-clear).
const GPIO_PORT_EOI_L: usize = 0x0060;
const GPIO_PORT_EOI_H: usize = 0x0064;
/// Debounce enable.
const GPIO_DBCLK_EN_L: usize = 0x0030;
const GPIO_DBCLK_EN_H: usize = 0x0034;

// ── Write-enable mask (RK3588 V2 GPIO) ──────────────────────────────────────
// The RK3588 GPIO V2 controller uses a write-enable scheme: bits [31:16] are
// write-enable masks for bits [15:0].  To change a bit, set the corresponding
// mask bit to 1.  This allows atomic per-bit updates without read-modify-write.

#[inline]
fn write_masked(base: usize, offset: usize, pin_in_half: u32, value: bool) {
    let mask = 1u32 << (pin_in_half + 16);
    let data = if value { 1u32 << pin_in_half } else { 0 };
    unsafe {
        ((base + offset) as *mut u32).write_volatile(mask | data);
    }
}

#[inline]
fn read_reg(base: usize, offset: usize) -> u32 {
    unsafe { ((base + offset) as *const u32).read_volatile() }
}

// ── Public types ─────────────────────────────────────────────────────────────

/// A GPIO pin identifier: bank (0–4) and pin (0–31).
#[derive(Copy, Clone, PartialEq, Eq)]
pub struct GpioPin {
    pub bank: u8,
    pub pin: u8,
}

impl GpioPin {
    pub const fn new(bank: u8, pin: u8) -> Self {
        Self { bank, pin }
    }

    /// Convenience: GPIO4_C1 = bank 4, group C (=2), bit 1 → pin 17.
    pub const fn from_group(bank: u8, group: u8, bit: u8) -> Self {
        Self {
            bank,
            pin: group * 8 + bit,
        }
    }

    fn base(&self) -> usize {
        GPIO_BANKS[self.bank as usize]
    }

    fn half_offset(&self, lo: usize, hi: usize) -> (usize, u32) {
        if self.pin < 16 {
            (lo, self.pin as u32)
        } else {
            (hi, (self.pin - 16) as u32)
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Direction {
    Input,
    Output,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Edge {
    Rising,
    Falling,
}

// ── Public API ───────────────────────────────────────────────────────────────

/// Set pin direction (input or output).
pub fn set_direction(pin: GpioPin, dir: Direction) {
    let base = pin.base();
    let (off, bit) = pin.half_offset(GPIO_SWPORT_DDR_L, GPIO_SWPORT_DDR_H);
    write_masked(base, off, bit, dir == Direction::Output);
}

/// Write a digital value to an output pin.
pub fn write_pin(pin: GpioPin, high: bool) {
    let base = pin.base();
    let (off, bit) = pin.half_offset(GPIO_SWPORT_DR_L, GPIO_SWPORT_DR_H);
    write_masked(base, off, bit, high);
}

/// Read the current level of a pin (works for both input and output pins).
pub fn read_pin(pin: GpioPin) -> bool {
    let base = pin.base();
    let val = read_reg(base, GPIO_EXT_PORT);
    val & (1 << pin.pin) != 0
}

/// Enable edge-triggered interrupt on a pin.
pub fn enable_interrupt(pin: GpioPin, edge: Edge) {
    let base = pin.base();
    let (en_off, bit) = pin.half_offset(GPIO_INT_EN_L, GPIO_INT_EN_H);
    let (mask_off, _) = pin.half_offset(GPIO_INT_MASK_L, GPIO_INT_MASK_H);
    let (type_off, _) = pin.half_offset(GPIO_INT_TYPE_L, GPIO_INT_TYPE_H);
    let (pol_off, _) = pin.half_offset(GPIO_INT_POLARITY_L, GPIO_INT_POLARITY_H);

    // Set edge mode.
    write_masked(base, type_off, bit, true); // 1 = edge
                                             // Set polarity: 1 = rising, 0 = falling.
    write_masked(base, pol_off, bit, edge == Edge::Rising);
    // Unmask.
    write_masked(base, mask_off, bit, false); // 0 = unmasked
                                              // Enable.
    write_masked(base, en_off, bit, true);
}

/// Disable interrupt on a pin.
pub fn disable_interrupt(pin: GpioPin) {
    let base = pin.base();
    let (en_off, bit) = pin.half_offset(GPIO_INT_EN_L, GPIO_INT_EN_H);
    write_masked(base, en_off, bit, false);
}

/// Check if a pin has a pending interrupt.
pub fn interrupt_pending(pin: GpioPin) -> bool {
    let base = pin.base();
    let val = read_reg(base, GPIO_INT_STATUS);
    val & (1 << pin.pin) != 0
}

/// Clear a pending interrupt (end-of-interrupt).
pub fn clear_interrupt(pin: GpioPin) {
    let base = pin.base();
    let (off, bit) = pin.half_offset(GPIO_PORT_EOI_L, GPIO_PORT_EOI_H);
    write_masked(base, off, bit, true);
}

/// Enable debounce filtering on a pin.
pub fn enable_debounce(pin: GpioPin) {
    let base = pin.base();
    let (off, bit) = pin.half_offset(GPIO_DBCLK_EN_L, GPIO_DBCLK_EN_H);
    write_masked(base, off, bit, true);
}

// ── Well-known pins for Orange Pi 5 Ultra ────────────────────────────────────

/// WiFi REG_ON (power enable) — GPIO4_B4 (pin 12).
pub const WIFI_REG_ON: GpioPin = GpioPin::from_group(4, 1, 4); // B=1, bit 4
/// WiFi WAKE_HOST — GPIO4_B5 (pin 13).
pub const WIFI_WAKE_HOST: GpioPin = GpioPin::from_group(4, 1, 5);
/// User LED (active-low) — GPIO3_C4 (pin 20).
pub const USER_LED: GpioPin = GpioPin::from_group(3, 2, 4);
// `HDMI_HPD` (GPIO4_B6) removed 2026-12-16: that pin is the Orange Pi 5B's
// HDMI0 tx_on / `frl-enable-gpios` line, not an HPD input, and it now comes
// from the board table (`crate::boards`, `HdmiTx::frl_enable`).
