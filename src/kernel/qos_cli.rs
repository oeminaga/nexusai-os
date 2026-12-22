//! `qos` console verb (2026-12-18): the RK3588 memory-bus priority words.
//!
//! `qos [status]` shows, per bus master this kernel powers, the five raw
//! words and the value held for a local inference.  `qos set` writes a
//! priority word until reboot, `qos llm` holds one only while a local
//! inference runs, `qos npu-wqos` sets the NPU cores' write `QoS`, `qos reset`
//! goes back to what the boot firmware left.  All RAM-only A/B switches like
//! `hdmi reclaim`; everything but `status` is refused for agent origin.
//!
//! The words are shown and taken RAW: their field layout is not in the TRM
//! (`drivers/noc_qos.rs` file head).  The display's own masters need a typed
//! `CONFIRM` - a starved scanout is a broken picture.  Board-unverified.

use crate::drivers::uart::Uart;

#[cfg(feature = "soc-rk3588")]
const USAGE: &str = "usage: qos [status] | set <master> <value> | llm <master> <value>|off | npu-wqos <0-7> | reset   (vop_* also needs CONFIRM)";

#[cfg(not(feature = "soc-rk3588"))]
pub fn handle(_args: &str, uart: &mut Uart, _agent_origin: bool) {
    uart.write_line("qos: this build has no memory-bus priority registers (RK3588 boards only)");
}

#[cfg(feature = "soc-rk3588")]
fn parse_value(s: &str) -> Option<u32> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) if !h.is_empty() => u32::from_str_radix(h, 16).ok(),
        Some(_) => None,
        None => s.parse().ok(),
    }
}

#[cfg(feature = "soc-rk3588")]
fn status(uart: &mut Uart) {
    use crate::drivers::noc_qos::{MASTERS, N};
    use crate::drivers::noc_qos_rk3588 as q;
    use alloc::format;

    uart.write_line(
        "qos: memory-bus priority words, raw (layout not in the TRM; board-unverified)",
    );
    for i in 0..N {
        let name = MASTERS[i].name;
        let held = match q::wanted(i) {
            Some(v) => format!(" llm={v:#x}"),
            None => alloc::string::String::new(),
        };
        match q::read(i) {
            Some(w) => {
                let boot = match q::boot_value(i) {
                    Some(b) if b != w[0] => format!(" (boot {b:#x})"),
                    _ => alloc::string::String::new(),
                };
                uart.write_line(&format!(
                    "  {name:<9} priority={:#x}{boot} mode={:#x} bandwidth={:#x} saturation={:#x} ext={:#x}{held}",
                    w[0], w[1], w[2], w[3], w[4]
                ));
            }
            None => uart.write_line(&format!("  {name:<9} domain off{held}")),
        }
    }
    match q::npu_wqos() {
        Some(l) => uart.write_line(&format!(
            "  npu write qos (NPU_GRF 0x48): core0={} core1={} core2={}",
            l[0], l[1], l[2]
        )),
        None => uart.write_line("  npu write qos: domain off"),
    }
    let (applied, skipped) = q::counters();
    uart.write_line(&format!(
        "  held for an inference: {applied} writes this boot, {skipped} starts skipped; no cpu entry exists"
    ));
}

#[cfg(feature = "soc-rk3588")]
pub fn handle(args: &str, uart: &mut Uart, agent_origin: bool) {
    use crate::drivers::noc_qos;
    use crate::drivers::noc_qos_rk3588 as q;
    use alloc::format;

    let mut it = args.split_ascii_whitespace();
    let sub = it.next().unwrap_or("status");
    if sub == "status" {
        if it.next().is_some() {
            uart.write_line(USAGE);
        } else {
            status(uart);
        }
        return;
    }
    if agent_origin {
        uart.write_line("qos: refused for agent origin");
        return;
    }
    match sub {
        "reset" => {
            let n = q::reset();
            uart.write_line(&format!(
                "qos: inference values forgotten, {n} masters put back to the boot value"
            ));
        }
        "npu-wqos" => match it.next().and_then(|s| s.parse::<u8>().ok()) {
            Some(l) if l <= 7 && it.next().is_none() => {
                uart.write_line(if q::set_npu_wqos(l) {
                    "qos: npu write qos set (until reboot)"
                } else {
                    "qos: npu write qos NOT set (domain off, or the value did not read back)"
                });
            }
            _ => uart.write_line(USAGE),
        },
        "set" | "llm" => {
            let (Some(name), Some(val)) = (it.next(), it.next()) else {
                uart.write_line(USAGE);
                return;
            };
            let confirm = it.next();
            if it.next().is_some() || confirm.is_some_and(|c| c != "CONFIRM") {
                uart.write_line(USAGE);
                return;
            }
            let Some(i) = noc_qos::find(name) else {
                uart.write_line("qos: no such master (see qos status)");
                return;
            };
            if sub == "llm" && val == "off" {
                q::set_wanted(i, None);
                uart.write_line("qos: no value held for this master during an inference");
                return;
            }
            let Some(v) = parse_value(val) else {
                uart.write_line(USAGE);
                return;
            };
            if noc_qos::needs_confirm(i) && confirm.is_none() {
                uart.write_line(
                    "qos: this is the display's own read; starved, the picture breaks. Add CONFIRM to do it.",
                );
                return;
            }
            if sub == "llm" {
                q::set_wanted(i, Some(v));
                uart.write_line(
                    "qos: value held while a local inference runs, old value back afterwards (until reboot)",
                );
            } else if q::write_priority(i, v) {
                uart.write_line("qos: priority word written (until reboot; qos reset undoes it)");
            } else {
                uart.write_line("qos: NOT written (domain off, or the value did not read back)");
            }
        }
        _ => uart.write_line(USAGE),
    }
}
