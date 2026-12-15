#![no_main]

use libfuzzer_sys::fuzz_target;

// The real kernel DICOM module is self-contained (`no_std + alloc`), so it
// mounts directly with no shims.
#[allow(dead_code)]
#[path = "../../src/kernel/dicom.rs"]
mod dicom;

fuzz_target!(|data: &[u8]| {
    // Real kernel decoders — must never panic on arbitrary input.
    if let Ok((pdu_type, body, _consumed)) = dicom::decode_pdu(data) {
        if pdu_type == dicom::PDU_A_ASSOCIATE_RQ {
            if let Ok(rq) = dicom::parse_associate_rq(body) {
                // Drive the negotiation policy over whatever parsed out.
                for pc in &rq.pres_contexts {
                    let _ = dicom::negotiate_pres_context(pc);
                }
            }
        }
    }
    // DIMSE command-set parser on the raw stream (Implicit VR Little
    // Endian): every length field is attacker-controlled here.
    if let Ok(cmd) = dicom::parse_dimse_command(data) {
        let _ = cmd.command_field;
        let _ = cmd.command_group_length;
        let _ = cmd.affected_sop_class_uid.len();
        let _ = cmd.affected_sop_instance_uid.len();
    }
});
