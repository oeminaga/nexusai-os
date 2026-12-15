#![no_main]

//! Fuzz the USB MTP responder (2026-11-16, recording export plan 2 Task 2):
//! the whole PC-facing surface of the export.  The input is split into
//! containers at each little-endian length prefix and fed to one responder
//! with an open session, so multi-transaction state is exercised too.

use libfuzzer_sys::fuzz_target;

extern crate alloc;

#[allow(dead_code)]
#[path = "../../src/kernel/mtp_proto.rs"]
mod mtp_proto;

use mtp_proto::{ExportStore, ObjectMeta, Responder};

struct Store;

impl ExportStore for Store {
    fn visible(&mut self) -> bool {
        true
    }
    fn handles(&mut self) -> Vec<u32> {
        vec![1, 2]
    }
    fn meta(&mut self, handle: u32) -> Option<ObjectMeta> {
        (handle == 1 || handle == 2).then(|| ObjectMeta {
            name: "scan.zip".into(),
            size: u64::from(handle) * 4096,
            modified_unix: 1_763_000_000,
        })
    }
}

fuzz_target!(|data: &[u8]| {
    let mut r = Responder::new("NexusAI Recordings", "fuzz", "FUZZ");
    let mut s = Store;
    let open = [16u8, 0, 0, 0, 1, 0, 0x02, 0x10, 0, 0, 0, 0, 1, 0, 0, 0];
    let _ = r.handle(&open, &mut s);
    let mut rest = data;
    while !rest.is_empty() {
        let n = if rest.len() >= 4 {
            (u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize).clamp(1, rest.len())
        } else {
            rest.len()
        };
        let reply = r.handle(&rest[..n], &mut s);
        if let mtp_proto::DataPhase::Object {
            handle,
            offset,
            len,
        } = reply.data
        {
            let m = s
                .meta(handle)
                .expect("object phase only for a known handle");
            assert!(offset + len <= m.size, "object phase past the end");
        }
        rest = &rest[n..];
    }
});
