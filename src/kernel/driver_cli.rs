//! Console commands for signed EL0 and native EL1 driver packages.

use crate::drivers::uart::Uart;
use alloc::vec::Vec;

const USAGE: &str = "driver: usage driver list | install <name> | remove <name> | run <name> | scan <bus> | pnp [on|off|status] | restore";

pub fn handle(args: &[u8], uart: &mut Uart) {
    let Ok(text) = core::str::from_utf8(args) else {
        uart.write_line(USAGE);
        return;
    };
    let tokens: Vec<&str> = text.split_whitespace().collect();
    match tokens.as_slice() {
        [] | ["list"] => {
            let drivers = super::driver_service::list();
            if drivers.is_empty() {
                uart.write_line("driver: no installed modules");
            }
            for desc in drivers {
                uart.write_line(&alloc::format!(
                    "{}  script={}  {} {:#04x}",
                    desc.name,
                    desc.script_id,
                    desc.bus_name,
                    desc.address
                ));
                if desc.native_el1 {
                    let irq = super::el1_service::irq_status();
                    uart.write_line(&alloc::format!(
                        "native irq: calls={} delivered={} busy={} inactive={}",
                        irq.calls,
                        irq.delivered,
                        irq.busy,
                        irq.inactive
                    ));
                }
            }
        }
        ["install", name] => match super::driver_service::install_named(name) {
            Ok(desc) => uart.write_line(&alloc::format!(
                "driver: installed {} script={} {} {:#04x}",
                desc.name,
                desc.script_id,
                desc.bus_name,
                desc.address
            )),
            Err(error) => uart.write_line(error),
        },
        ["remove", name] => match super::driver_service::remove(name) {
            Ok(()) => uart.write_line("driver: removed"),
            Err(error) => uart.write_line(error),
        },
        ["run", name] => match super::driver_service::run(name) {
            Ok((pid, status)) => uart.write_line(&alloc::format!(
                "driver: {name} pid={pid} exited status={status}"
            )),
            Err(error) => uart.write_line(error),
        },
        ["scan", bus] => match super::driver_service::scan(bus) {
            Ok(results) if results.is_empty() => {
                uart.write_line("driver: no matching installed module found")
            }
            Ok(results) => {
                for result in results {
                    uart.write_line(&alloc::format!(
                        "driver: {} pid={} address={:#04x} exited status={}",
                        result.driver,
                        result.pid,
                        result.address,
                        result.status
                    ));
                }
            }
            Err(error) => uart.write_line(error),
        },
        ["pnp"] | ["pnp", "status"] => {
            let status = super::driver_service::pnp_status();
            uart.write_line(&alloc::format!(
                "driver pnp: {} tracked={} present={} polls={} launches={} errors={}",
                if status.enabled { "on" } else { "off" },
                status.tracked,
                status.present,
                status.polls,
                status.launches,
                status.errors
            ));
        }
        ["pnp", "on"] => {
            super::driver_service::set_pnp(true);
            uart.write_line("driver pnp: on (RAM-only setting; on at boot)");
        }
        ["pnp", "off"] => {
            super::driver_service::set_pnp(false);
            uart.write_line("driver pnp: off (RAM-only setting; on at boot)");
        }
        ["test", "plug"] | ["test", "unplug"] => {
            #[cfg(feature = "driver-test-device")]
            {
                let attached = tokens[1] == "plug";
                super::driver_service::test_set_attached(attached);
                uart.write_line(&alloc::format!(
                    "driver: virtual device {}",
                    if attached { "attached" } else { "detached" }
                ));
            }
            #[cfg(not(feature = "driver-test-device"))]
            uart.write_line("driver: virtual test device is not built into this image");
        }
        ["restore"] => {
            let (installed, failed) = super::driver_service::restore();
            uart.write_line(&alloc::format!(
                "driver: restored={installed} failed={failed}"
            ));
        }
        _ => uart.write_line(USAGE),
    }
}
