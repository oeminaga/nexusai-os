#![no_main]

//! Fuzz the management formats (2026-12-25): a profile body as delivered, the
//! device's own state file, and what a device and the service send each other.  A state that parses must serialize to a text
//! that parses to the same text again, also after a profile was applied to it.

use libfuzzer_sys::fuzz_target;
use nxmdm::{profile, report, sync, State};

fuzz_target!(|data: &[u8]| {
    if let Some((profile, signature)) = sync::unpack(data) {
        assert_eq!(sync::pack(profile, signature).as_deref(), Some(data));
    }
    let Ok(text) = core::str::from_utf8(data) else {
        return;
    };
    let _ = report::parse(text);
    let state = State::parse(text).unwrap_or_default();
    let next = match profile::parse(text) {
        Ok(p) => state.apply(&p),
        Err(_) => state,
    };
    let written = next.serialize();
    let again = State::parse(&written).expect("a written state must read back");
    assert_eq!(written, again.serialize());
});
