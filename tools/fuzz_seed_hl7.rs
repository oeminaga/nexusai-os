// One-off seed generator: emits valid HL7 v2 messages built by the real
// kernel builders into the hl7_parser fuzz corpus. Not part of the build.
//
// Run from the repository root (the corpus is git-ignored, and
// `tools/medical_test_env/clients.py` posts `seed_oru_r01.bin` to the MLLP
// listener in `make test-medical-e2e`):
//
//   rustc --edition 2021 tools/fuzz_seed_hl7.rs -o /tmp/fuzz_seed_hl7 \
//     && /tmp/fuzz_seed_hl7
//
// 2026-12-12: brought back in step with hl7.rs (the builders moved to the
// wall clock under TIME-001 and this file no longer compiled), and the
// seeds regenerated after the OBX-11 / OBX-14 / OBR-25 position fix.  The
// time is fixed so the seeds are reproducible.
mod kernel {
    pub mod audit {
        pub fn current_tick() -> u32 {
            0
        }
    }
    pub(crate) use super::time_civil_impl as time_civil;
    pub mod wallclock {
        pub fn now_unix_secs() -> Option<u64> {
            None
        }
    }
}

// At the crate root: see fuzz/fuzz_targets/hl7_parser.rs.
#[allow(dead_code)]
#[path = "../src/kernel/time_civil.rs"]
mod time_civil_impl;

/// 2026-01-01T00:00:00Z.
const T0: u64 = 1_767_225_600;

#[allow(dead_code)]
#[path = "../src/kernel/hl7.rs"]
mod hl7;

fn main() {
    let obs = [hl7::Hl7Observation {
        set_id: 1,
        value_type: "NM",
        loinc_code: "8867-4",
        loinc_name: "Heart rate",
        value: "72",
        units: "/min",
        result_status: "F",
    }];
    let msg = hl7::Hl7Message {
        sending_app: "NEXUSAI_OS",
        sending_facility: "CLINIC_A",
        receiving_app: "EHR",
        recv_facility: "HOSPITAL",
        msg_control_id: "CTRL0001",
        patient_id: "PAT-123",
        patient_last: "Doe",
        patient_first: "Jane",
        dob: "19800101",
        obs_placer_id: "ORD-1",
        obs_universal_id: "85354-9",
        obs_universal_nm: "Blood pressure panel",
        observations: &obs,
    };
    let oru = hl7::build_oru_r01_at(&msg, T0);
    std::fs::write("fuzz/corpus/hl7_parser/seed_oru_r01.bin", &oru).unwrap();

    let adt = hl7::build_adt_a01_at(
        &hl7::AdtPatient {
            sending_app: "NEXUSAI_OS",
            sending_facility: "CLINIC_A",
            receiving_app: "EHR",
            recv_facility: "HOSPITAL",
            msg_control_id: "CTRL0002",
            patient_id: "PAT-123",
            patient_last: "Doe",
            patient_first: "Jane",
            dob: "19800101",
            sex: "F",
            admit_date_time: "20260912000000",
            attending_doctor: "Smith^John",
            ward_location: "WARD3^BED12",
        },
        T0,
    );
    std::fs::write("fuzz/corpus/hl7_parser/seed_adt_a01.bin", &adt).unwrap();

    // Mutated-but-plausible seeds: escapes in fields, empty optional fields.
    let esc =
        b"MSH|^~\\&|APP\\F\\X|FAC\\S\\Y|EHR|HOSP|20260912||ORU^R01|CTRL\\T\\Z|P|2.5.1\rPID|1\r";
    std::fs::write("fuzz/corpus/hl7_parser/seed_escapes.bin", esc).unwrap();
    let sparse = b"MSH|^~\\&||||||||2.3\r";
    std::fs::write("fuzz/corpus/hl7_parser/seed_sparse.bin", sparse).unwrap();

    println!("wrote 4 seeds");
}
