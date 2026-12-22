//! Hardware bus policy (2026-11-04, I2C/SPI app + operator access).  Pure
//! leaf, host-tested: the per-board bus table, ownership / pin-conflict
//! rules, delegation tiers, the agent-origin decision and the persisted
//! `/etc/agentic/hw_bus.conf` text format.  No MMIO and no crate-internal
//! imports, so `tests/kernel_unit_tests.rs` mounts the real file via `#[path]`.
//!
//! Kernel-owned buses (I2C0/I2C2/I2C6/SPI2) are refused by EVERY new path,
//! scan and read included: a quick-write scan can clear-on-read PMIC /
//! regulator registers (ISO 14971 hazard: NPU rail, CPU supply).
//!
//! Compliance: SOC 2 CC6.1 (least privilege), CC8.1 / ISO 27001 A.8.32
//! (enable state is an audited configuration change), IEC 62304 §5.5.2.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write as _;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusKind {
    I2c,
    Spi,
    /// Header UART (2026-11-30, sensor sources): a byte stream to an
    /// external sensor.  `freq` is the baud rate.
    Uart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Owner {
    Kernel,
    Header,
}

/// One pinmux assignment. `pin` is 0..31 within the bank (A0=0 ... D7=31).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinFn {
    pub bank: u8,
    pub pin: u8,
    pub func: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct BusDesc {
    pub name: &'static str,
    pub kind: BusKind,
    pub controller: u8,
    pub owner: Owner,
    pub pins: &'static [PinFn],
    pub cs_lines: u8,
    pub conflicts: &'static [&'static str],
}

const fn p(bank: u8, pin: u8, func: u8) -> PinFn {
    PinFn { bank, pin, func }
}

// Header UARTs (2026-11-30).  Groups and function 10 from the 5B DTS
// (.state/tmp/rk3588s-orangepi-5b.dts): `uart0m2-xfer` = <4 PA4 10>,
// <4 PA3 10>; `uart3m0-xfer` = <1 PC0 10>, <1 PC1 10>.  Mainline
// rk3588s-pinctrl.dtsi lists RX first in each pair (uart0_rx_m2 = GPIO4_A4,
// uart0_tx_m2 = GPIO4_A3; uart3_rx_m0 = GPIO1_C0, uart3_tx_m0 = GPIO1_C1) -
// RX/TX direction and the physical header pins are BOARD-VERIFY, like the
// groups below.  uart3m0 shares GPIO1_C0/C1 with i2c3m0 and spi4m0.
static UART0_PINS: [PinFn; 2] = [p(4, 4, 10), p(4, 3, 10)]; // GPIO4_A4 rx, GPIO4_A3 tx
static UART3_PINS: [PinFn; 2] = [p(1, 16, 10), p(1, 17, 10)]; // GPIO1_C0 rx, GPIO1_C1 tx
                                                              // pin = bank-relative index: A0=0, B0=8, C0=16, D0=24.
static I2C1_PINS: [PinFn; 2] = [p(0, 28, 9), p(0, 29, 9)]; // GPIO0_D4/D5 (i2c1m2)
static I2C3_PINS: [PinFn; 2] = [p(1, 17, 9), p(1, 16, 9)]; // GPIO1_C1/C0 (i2c3m0)
static I2C5_PINS: [PinFn; 2] = [p(1, 14, 9), p(1, 15, 9)]; // GPIO1_B6/B7 (i2c5m3)
static SPI4_PINS: [PinFn; 5] = [
    p(1, 18, 8), // GPIO1_C2
    p(1, 17, 8), // GPIO1_C1
    p(1, 16, 8), // GPIO1_C0
    p(1, 19, 8), // CS0 GPIO1_C3
    p(1, 20, 8), // CS1 GPIO1_C4
]; // spi4m0
static SPI0_PINS: [PinFn; 3] = [p(1, 9, 8), p(1, 10, 8), p(1, 11, 8)]; // GPIO1_B1-B3 (spi0m2)
static I2C2_PINS: [PinFn; 2] = [p(0, 15, 9), p(0, 16, 9)]; // GPIO0_B7/C0

// Board table: Orange Pi 5B.  Pin groups are DTS-derived and the SoC-level
// mux values (bank, pin, func) are VERIFIED against the in-repo
// .state/tmp/rk3588s-orangepi-5b.dts pinctrl nodes (i2c1m2/i2c3m0/i2c5m3
// func 9, spi4m0/spi0m2 func 8).  The vendor kernel
// (orangepi-xunlong/linux-orangepi, orange-pi-5.10-rk35xx) also ships
// header overlays for exactly these groups (rk3588-i2c1-m2, -i2c3-m0,
// -i2c5-m3, -spi0-m2-cs0-cs1, -spi4-m0-cs1), which supports them being
// user-facing - but overlays are SoC-generic, so that is not proof.
// Physical 26-pin-header numbers: UNCONFIRMED (board-verify).  Sources tried
// 2026-11-04 without success: orangepi.org wiki (ECONNREFUSED), the vendor
// overlay README (no pin table; overlay .dts files carry no header pins),
// the in-repo 5B DTS (no header comments).  The user-manual PDF was not
// reachable.  Note the vendor ships no spi4-m0 CS0-only overlay, only CS1;
// verify GPIO1_C3 (CS0) is free on the header before relying on cs=0.
// Do not trust a group as "on the header" until a board/manual check.
static TABLE_5B: [BusDesc; 11] = [
    BusDesc {
        name: "i2c0",
        kind: BusKind::I2c,
        controller: 0,
        owner: Owner::Kernel,
        pins: &[],
        cs_lines: 0,
        conflicts: &[],
    },
    BusDesc {
        name: "i2c2",
        kind: BusKind::I2c,
        controller: 2,
        owner: Owner::Kernel,
        pins: &I2C2_PINS,
        cs_lines: 0,
        conflicts: &[],
    },
    BusDesc {
        name: "i2c6",
        kind: BusKind::I2c,
        controller: 6,
        owner: Owner::Kernel,
        pins: &[],
        cs_lines: 0,
        conflicts: &[],
    },
    BusDesc {
        name: "spi2",
        kind: BusKind::Spi,
        controller: 2,
        owner: Owner::Kernel,
        pins: &[],
        cs_lines: 0,
        conflicts: &[],
    },
    BusDesc {
        name: "i2c1",
        kind: BusKind::I2c,
        controller: 1,
        owner: Owner::Header,
        pins: &I2C1_PINS,
        cs_lines: 0,
        conflicts: &[],
    },
    BusDesc {
        name: "i2c3",
        kind: BusKind::I2c,
        controller: 3,
        owner: Owner::Header,
        pins: &I2C3_PINS,
        cs_lines: 0,
        conflicts: &["spi4", "uart3"],
    },
    BusDesc {
        name: "i2c5",
        kind: BusKind::I2c,
        controller: 5,
        owner: Owner::Header,
        pins: &I2C5_PINS,
        cs_lines: 0,
        conflicts: &[],
    },
    BusDesc {
        name: "spi4",
        kind: BusKind::Spi,
        controller: 4,
        owner: Owner::Header,
        pins: &SPI4_PINS,
        cs_lines: 2,
        conflicts: &["i2c3", "uart3"],
    },
    BusDesc {
        name: "spi0",
        kind: BusKind::Spi,
        controller: 0,
        owner: Owner::Header,
        pins: &SPI0_PINS,
        cs_lines: 1,
        conflicts: &[],
    },
    BusDesc {
        name: "uart0",
        kind: BusKind::Uart,
        controller: 0,
        owner: Owner::Header,
        pins: &UART0_PINS,
        cs_lines: 0,
        conflicts: &[],
    },
    BusDesc {
        name: "uart3",
        kind: BusKind::Uart,
        controller: 3,
        owner: Owner::Header,
        pins: &UART3_PINS,
        cs_lines: 0,
        conflicts: &["i2c3", "spi4"],
    },
];

pub fn table_5b() -> &'static [BusDesc] {
    &TABLE_5B
}

/// Active board table: populated only under `board-orangepi-5b`.
pub fn table() -> &'static [BusDesc] {
    #[cfg(feature = "board-orangepi-5b")]
    {
        table_5b()
    }
    #[cfg(not(feature = "board-orangepi-5b"))]
    {
        &[]
    }
}

pub fn find_in<'a>(t: &'a [BusDesc], name: &str) -> Option<&'a BusDesc> {
    t.iter().find(|b| b.name.eq_ignore_ascii_case(name))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denial {
    NoSuchBus,
    KernelOwned,
    Disabled,
    Conflict(&'static str),
    BadCs,
}

/// Stable operator-facing wording for a [`Denial`] (2026-11-04).  The
/// console verbs, the boot re-apply status note and the audit trail all key
/// off this one table so the same refusal reads the same everywhere.  The
/// conflicting bus name is not embedded (no alloc); callers that want it
/// match `Denial::Conflict(name)` themselves.
pub fn denial_reason(d: Denial) -> &'static str {
    match d {
        Denial::NoSuchBus => "no such bus",
        Denial::KernelOwned => "kernel-owned bus",
        Denial::Disabled => "bus disabled",
        Denial::Conflict(_) => "conflicting bus enabled",
        Denial::BadCs => "bad chip-select",
    }
}

fn is_enabled(enabled: &[&str], name: &str) -> bool {
    enabled.iter().any(|e| e.eq_ignore_ascii_case(name))
}

/// May an app / verb use `name` right now?  Kernel buses never; header buses
/// only when enabled.
pub fn may_open<'a>(t: &'a [BusDesc], name: &str, enabled: &[&str]) -> Result<&'a BusDesc, Denial> {
    let b = find_in(t, name).ok_or(Denial::NoSuchBus)?;
    if b.owner == Owner::Kernel {
        return Err(Denial::KernelOwned);
    }
    if !is_enabled(enabled, b.name) {
        return Err(Denial::Disabled);
    }
    Ok(b)
}

/// May `name` be switched on given the already-enabled set?
pub fn may_enable<'a>(
    t: &'a [BusDesc],
    name: &str,
    enabled: &[&str],
) -> Result<&'a BusDesc, Denial> {
    let b = find_in(t, name).ok_or(Denial::NoSuchBus)?;
    if b.owner == Owner::Kernel {
        return Err(Denial::KernelOwned);
    }
    for c in b.conflicts {
        if is_enabled(enabled, c) {
            return Err(Denial::Conflict(c));
        }
    }
    Ok(b)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Advisory,
    Staged,
    Full,
}

/// Delegation tier of a console verb; `None` = not a bus verb.  Unknown
/// subcommands of a bus verb get the strictest tier.
pub fn delegation_tier(verb: &[u8], sub: &[u8]) -> Option<Tier> {
    match verb {
        b"bus" => Some(match sub {
            b"list" => Tier::Advisory,
            _ => Tier::Full,
        }),
        b"i2c" => Some(match sub {
            b"scan" | b"read" => Tier::Staged,
            _ => Tier::Full,
        }),
        b"spi" => Some(Tier::Full),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Open,
    Read,
    Write,
}

/// Agent-origin scripts: open + read need Staged; writes / SPI need Full.
pub fn agent_may(op: Op, tier: Tier) -> bool {
    match op {
        Op::Open | Op::Read => matches!(tier, Tier::Staged | Tier::Full),
        Op::Write => tier == Tier::Full,
    }
}

// ── `machine` FFI helpers (2026-11-04) ──────────────────────────────────────
// Pure so the handle / errno / agent-gate contract of `hw_bus_ffi` is
// host-tested.  The FFI itself only adds the capability check, the audit row
// and the driver call through `hw_bus::i2c` / `hw_bus::spi`.

/// Stock `MicroPython` / POSIX errno values the `machine` shim raises as
/// `OSError(errno)` (spec "App API").
pub mod errno {
    pub const EPERM: i32 = 1;
    pub const EIO: i32 = 5;
    pub const EBUSY: i32 = 16;
    pub const ENODEV: i32 = 19;
    pub const EINVAL: i32 = 22;
    pub const ETIMEDOUT: i32 = 110;
}

/// Policy refusal -> errno.  "No such bus", "disabled" and "kernel-owned"
/// all read as ENODEV, as the spec asks (an app cannot tell a protected bus
/// from an absent one); a bad chip-select is an argument error.
pub fn denial_errno(d: Denial) -> i32 {
    match d {
        Denial::NoSuchBus | Denial::KernelOwned | Denial::Disabled | Denial::Conflict(_) => {
            errno::ENODEV
        }
        Denial::BadCs => errno::EINVAL,
    }
}

/// App handle for a bus = its index in the board table.
pub fn handle_of(t: &[BusDesc], name: &str) -> Option<usize> {
    t.iter().position(|b| b.name.eq_ignore_ascii_case(name))
}

/// Validate an app-supplied handle: in bounds, the expected kind (an I2C
/// handle passed to `spi_xfer` is refused), and a header row — a kernel
/// row's index is never a valid handle even if a script guesses it.  The
/// enabled check is NOT here: the transfer gate re-checks it every call.
pub fn handle_desc(t: &[BusDesc], h: i32, kind: BusKind) -> Option<&BusDesc> {
    let b = t.get(usize::try_from(h).ok()?)?;
    (b.kind == kind && b.owner == Owner::Header).then_some(b)
}

/// Agent-origin script gate.  `tier` = the current autonomy tier, `None`
/// when autonomy is Off or the image has no agent control plane: no bus
/// access at all for agent scripts then (fail closed).
pub fn agent_ffi_allowed(op: Op, tier: Option<Tier>) -> bool {
    tier.is_some_and(|t| agent_may(op, t))
}

/// Operation class of one `i2c_xfer` for the agent tier (fix round 1,
/// controller ruling 2026-11-04):
/// - no write bytes (plain read, or an address probe) -> Read;
/// - exactly one write byte followed by a read (8-bit memaddr) -> Read;
/// - any write with no read phase, or >= 2 write bytes before a read
///   (including a 16-bit `readfrom_mem`) -> Write, because on an
///   8-bit-register device `[reg, value]` IS a data write; letting it pass
///   as a "read" would bypass the Full tier.
///
/// Residual risk (accepted, ISO 14971): the single byte of a 1-byte
/// write + read can be a device COMMAND rather than a register address
/// (e.g. a sensor soft-reset or trigger opcode), and that reaches the
/// device at Staged.  The operator's `bus enable` is the control for what
/// is wired to a bus an agent can reach.
pub fn i2c_xfer_op(wr_len: usize, rd_len: usize) -> Op {
    if wr_len == 0 || (wr_len == 1 && rd_len > 0) {
        Op::Read
    } else {
        Op::Write
    }
}

/// Highest I2C SCL an app may ask for: Fast-mode Plus.
pub const I2C_MAX_HZ: u32 = 1_000_000;

/// Highest SPI SCLK: half the 200 MHz `clk_200m_src` (BAUDR divider >= 2;
/// keep in sync with `hw_bus::SPI_SRC_HZ`).
pub const SPI_MAX_HZ: u32 = 100_000_000;

/// App I2C freq check — applied at open AND on every transfer, because the
/// settings travel with each call (per object, never stored per bus).
pub fn valid_i2c_freq(freq: u32) -> bool {
    freq > 0 && freq <= I2C_MAX_HZ
}

/// App SPI settings check (open and every transfer): baud in range, SPI
/// mode 0..=3, chip-select below the bus's native CS line count.
pub fn valid_spi_args(b: &BusDesc, baud: u32, mode: u32, cs: u32) -> bool {
    baud > 0 && baud <= SPI_MAX_HZ && mode <= 3 && cs < u32::from(b.cs_lines)
}

/// Header UART input clock after `cru_rk3588::enable_uart`: the clock mux is
/// set to `xin24m` (clk-rk3588.c `clk_uartN_p` index 2), the one source whose
/// rate does not depend on a PLL setting.
pub const UART_SRC_HZ: u32 = 24_000_000;
/// Baud rates a header UART may be enabled at.  All divide 24 MHz with less
/// than 0.2 % error.  The default is deliberately slow (`UART_DEFAULT_BAUD`).
pub const UART_BAUDS: [u32; 5] = [9600, 19_200, 38_400, 57_600, 115_200];
/// Default: the receiver is POLLED from the service pump, not interrupt
/// driven, and the controller FIFO holds 64 bytes.  At 19200 baud the FIFO
/// takes 33 ms to fill, longer than a GUI frame, so a poll per frame loses
/// nothing; at 115200 it fills in 5.5 ms and a busy frame overruns it.
pub const UART_DEFAULT_BAUD: u32 = 19_200;

pub fn valid_uart_baud(baud: u32) -> bool {
    UART_BAUDS.contains(&baud)
}

/// 16550 divisor latch for `baud` (16x oversampling, rounded to nearest).
/// `None` for a baud outside `UART_BAUDS`.
pub fn uart_divisor(baud: u32) -> Option<u16> {
    if !valid_uart_baud(baud) {
        return None;
    }
    u16::try_from((UART_SRC_HZ + 8 * baud) / (16 * baud)).ok()
}

/// Background-GUI poll origin events (fix round 2, 2026-11-04).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BgEvent {
    /// A top-level agent-origin scope ended (the agent may have planted an
    /// app, a handler or a callback that the keep-alive poll runs later).
    AgentScopeEnded,
    /// `_gui.set_background_active(1)` from a script of this origin.
    Activated { agent: bool },
    /// `_gui.set_background_active(0)` from a script of this origin, with
    /// `apps_left` entries still in `gui._background_apps`.
    Deactivated { agent: bool, apps_left: u32 },
}

/// Sticky, fail-closed taint for the background-GUI poll (controller
/// ruling 2026-11-04).  While set, every keep-alive poll step runs
/// agent-origin, so handlers an agent planted (a whole app via
/// `gui._background_apps`, or a callback swapped onto an operator app) stay
/// autonomy-tier gated no matter which script last called
/// `set_background_active`.  Nothing operator-side downgrades it except an
/// operator-origin stop that leaves NO background app: then nothing the
/// agent planted can still run.  An agent-origin stop never clears it (the
/// agent scope re-taints on exit anyway).
pub fn bg_taint_next(taint: bool, ev: BgEvent) -> bool {
    match ev {
        BgEvent::AgentScopeEnded => true,
        BgEvent::Activated { agent } => taint || agent,
        BgEvent::Deactivated { agent, apps_left } => taint && (agent || apps_left > 0),
    }
}

// ── Console verb parsing / rendering (2026-11-04) ───────────────────────────
// Pure so the operator-facing text is host-tested; `cli.rs` only wires the
// verbs to `hw_bus` (the gate that actually enforces policy).

/// Where a `bus enable|disable` came from.  Locality is an explicit flag on
/// the session (`CliState::local_console`), never inferred from the principal:
/// sshd maps an unpinned validly-signed key to principal 0, and rbac.rs
/// documents 0 as reserved/never granted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The serial/local console (physical-access operator; out of scope per
    /// SECURITY.md, same trust as `fs acl` / `ota`; controller ruling
    /// 2026-11-04).  Audited under its principal (0).
    LocalConsole,
    Remote,
}

/// Does `bus enable|disable` need an RBAC `ModifyConfig` check?  Only the
/// local console is exempt; every remote session needs it, and remote
/// principal 0 is then denied because `has_permission` denies unknown users.
/// SOC 2 CC6.1.
pub fn needs_rbac(origin: Origin, _principal: u32) -> bool {
    origin != Origin::LocalConsole
}

/// Decimal or `0x` hex unsigned number.
pub fn parse_num(s: &str) -> Option<u32> {
    if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        // from_str_radix accepts a leading '+'; refuse it.
        if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return u32::from_str_radix(h, 16).ok();
    }
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

/// 7-bit I2C address, `0x50` or decimal; > 0x7f is refused.
pub fn parse_i2c_addr(s: &str) -> Result<u8, &'static str> {
    match parse_num(s) {
        Some(v) if v <= 0x7f => Ok(v as u8),
        Some(_) => Err("address must be 7-bit (0x00-0x7f)"),
        None => Err("bad address"),
    }
}

/// Hex bytes as one run (`a0ff01`) or space-separated tokens (`a0 ff`,
/// `0xa0 0xff`).  Every token must have an even digit count.
pub fn parse_hex_bytes(s: &str) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    for tok in s.split_whitespace() {
        let t = tok
            .strip_prefix("0x")
            .or_else(|| tok.strip_prefix("0X"))
            .unwrap_or(tok);
        if t.is_empty() || t.len() % 2 != 0 || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("bad hex bytes");
        }
        for i in (0..t.len()).step_by(2) {
            out.push(u8::from_str_radix(&t[i..i + 2], 16).map_err(|_| "bad hex bytes")?);
        }
    }
    if out.is_empty() {
        return Err("no bytes");
    }
    Ok(out)
}

/// i2cdetect-style grid for a 0x08..=0x77 probe: header plus one row per
/// 16 addresses; `ACKing` addresses print in hex, silent ones `--`, addresses
/// outside the probed range blank.
pub fn scan_grid(found: &[u8]) -> Vec<String> {
    let mut rows = Vec::new();
    rows.push(String::from(
        "     0  1  2  3  4  5  6  7  8  9  a  b  c  d  e  f",
    ));
    for hi in 0..8u8 {
        let mut line = alloc::format!("{:02x}:", hi * 16);
        for lo in 0..16u8 {
            let a = hi * 16 + lo;
            if !(0x08..=0x77).contains(&a) {
                line.push_str("   ");
            } else if found.contains(&a) {
                let _ = write!(line, " {a:02x}");
            } else {
                line.push_str(" --");
            }
        }
        rows.push(line);
    }
    rows
}

/// Console wording for a refusal on `bus` (names the conflicting bus, the
/// enable hint for a disabled one).
pub fn denial_text(bus: &str, d: Denial) -> String {
    match d {
        Denial::NoSuchBus => String::from("no such bus"),
        Denial::KernelOwned => String::from("kernel-owned"),
        Denial::Disabled => alloc::format!("disabled (bus enable {bus})"),
        Denial::Conflict(n) => alloc::format!("conflicts with enabled bus {n}"),
        Denial::BadCs => String::from("bad chip-select"),
    }
}

/// 16 bytes per line, `0000: aa bb ...`.
pub fn hexdump_lines(data: &[u8]) -> Vec<String> {
    data.chunks(16)
        .enumerate()
        .map(|(i, c)| {
            let mut l = alloc::format!("{:04x}:", i * 16);
            for b in c {
                let _ = write!(l, " {b:02x}");
            }
            l
        })
        .collect()
}

pub fn conf_serialize(enabled: &[(&str, u32)]) -> String {
    let mut s = String::new();
    for (n, f) in enabled {
        s.push_str(n);
        s.push_str(" freq=");
        s.push_str(&f.to_string_dec());
        s.push('\n');
    }
    s
}

trait DecStr {
    fn to_string_dec(&self) -> String;
}
impl DecStr for u32 {
    fn to_string_dec(&self) -> String {
        let mut digits = [0u8; 10];
        let mut n = *self;
        let mut i = digits.len();
        loop {
            i -= 1;
            digits[i] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        digits[i..].iter().map(|&d| d as char).collect()
    }
}

/// Parse the persisted file.  Rejects unknown, kernel-owned, duplicate and
/// conflicting entries and `freq=0`; a corrupt file must never enable
/// anything (review focus 2).
pub fn conf_parse(t: &[BusDesc], text: &str) -> Result<Vec<(String, u32)>, &'static str> {
    let mut out: Vec<(String, u32)> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut it = line.split_whitespace();
        let name = it.next().ok_or("empty line")?;
        let fr = it.next().ok_or("missing freq")?;
        if it.next().is_some() {
            return Err("trailing fields");
        }
        let hz = fr.strip_prefix("freq=").ok_or("expected freq=<hz>")?;
        let hz: u32 = hz.parse().map_err(|_| "bad freq")?;
        if hz == 0 {
            return Err("freq must be > 0");
        }
        let b = find_in(t, name).ok_or("unknown bus")?;
        if b.kind == BusKind::Uart && !valid_uart_baud(hz) {
            return Err("bad uart baud");
        }
        if out.iter().any(|(n, _)| n == b.name) {
            return Err("duplicate bus");
        }
        let names: Vec<&str> = out.iter().map(|(n, _)| n.as_str()).collect();
        match may_enable(t, b.name, &names) {
            Ok(_) => {}
            Err(Denial::KernelOwned) => return Err("kernel-owned bus"),
            Err(Denial::Conflict(_)) => return Err("conflicting buses"),
            Err(_) => return Err("bus not allowed"),
        }
        out.push((String::from(b.name), hz));
    }
    Ok(out)
}
