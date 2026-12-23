#![no_main]

use libfuzzer_sys::fuzz_target;

// Shim for the kernel-internal timestamp source referenced by hl7.rs
// (`crate::kernel::audit::current_tick`, used only by the builder half of
// the module).  The fuzzer exercises the inbound parser, which never calls
// it, but the whole file must still compile and link.
mod kernel {
    pub mod audit {
        pub fn current_tick() -> u32 {
            0
        }
    }
    // TIME (UCF TIME-001) moved HL7 timestamps onto the wall clock; the
    // builder half uses these.  time_civil is pure and mounted as-is; the
    // wall clock is stubbed unset (the fuzzer exercises the parser only).
    pub(crate) use super::time_civil_impl as time_civil;
    pub mod wallclock {
        pub fn now_unix_secs() -> Option<u64> {
            None
        }
    }
}

// Mounted at the crate root: a #[path] inside the inline `kernel` module
// resolves through a fuzz_targets/kernel/ directory that does not exist.
#[allow(dead_code)]
#[path = "../../src/kernel/time_civil.rs"]
mod time_civil_impl;

#[allow(dead_code)]
#[path = "../../src/kernel/hl7.rs"]
mod hl7;

// 2026-12-12: the typed parser and the in-RAM store behind it.  At the crate
// root under their kernel names: `hl7_store` reaches the parser as
// `super::hl7_msg`.
#[allow(dead_code)]
#[path = "../../src/kernel/hl7_msg.rs"]
mod hl7_msg;

#[allow(dead_code)]
#[path = "../../src/kernel/hl7_store.rs"]
mod hl7_store;

fuzz_target!(|data: &[u8]| {
    // The real SCP-side inbound MSH parser — must never panic on arbitrary
    // input (fixed-size field buffers, no heap).
    if let Ok(msh) = hl7::parse_msh(data) {
        // Force the extracted fields to be read so a bad internal state
        // cannot hide behind an unused result.
        let _ = msh.sending_app.as_bytes();
        let _ = msh.sending_facility.as_bytes();
        let _ = msh.message_type.as_bytes();
        let _ = msh.control_id.as_bytes();
        let _ = msh.processing_id.as_bytes();
        let _ = msh.version.as_str();

        // What the listener does next with a frame whose MSH parsed: typed
        // parse, then the store (twice, so the duplicate path runs too) and
        // the three display lines.  Must never panic.
        if let Ok(Some(t)) = hl7_msg::parse(data) {
            let key = || {
                hl7_store::MsgKey::new(
                    &[0; hl7_store::KEY_PEER_LEN],
                    msh.sending_app.as_bytes(),
                    msh.sending_facility.as_bytes(),
                    msh.control_id.as_bytes(),
                )
            };
            let mut store = hl7_store::Store::new();
            let from = hl7_msg::source(data, None);
            let _ = store.apply_once(t.clone(), key(), 1, from.clone());
            let _ = store.apply_once(t, key(), 2, from);
            for b in store.census() {
                let _ = hl7_store::census_line(b, 3);
            }
            for o in store.orders() {
                let _ = hl7_store::order_line(o, 3);
            }
            for r in store.results() {
                let _ = hl7_store::result_line(r, 3);
            }
            let _ = store.status_line();
        }
    } else {
        // The typed parser alone must also hold on a frame the MSH gate
        // refused (it is pure and may be called on anything).
        let _ = hl7_msg::parse(data);
    }
});
