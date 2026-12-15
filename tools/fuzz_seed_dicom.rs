// One-off seed generator: emits valid DICOM UL PDUs built by the real kernel
// builders into the dicom_parser fuzz corpus. Not part of the build.
#[allow(dead_code)]
#[path = "../src/kernel/dicom.rs"]
mod dicom;

fn main() {
    let pcs = [dicom::PresContextProposal {
        id: 1,
        abstract_syntax: "1.2.840.10008.1.1", // Verification
        transfer_syntaxes: &["1.2.840.10008.1.2"], // Implicit VR LE
    }];
    let rq = dicom::build_associate_rq(&dicom::AssociateRqParams {
        calling_ae: "NEXUSAI",
        called_ae: "PACS",
        pres_contexts: &pcs,
        max_pdu_length: 65536,
    })
    .unwrap();
    std::fs::write("fuzz/corpus/dicom_parser/seed_associate_rq.bin", &rq).unwrap();

    // C-ECHO-RQ command set wrapped in a P-DATA-TF (valid PDU stream).
    let pdata = dicom::build_pdata(1, true, true, &dicom::build_cecho_rq(7)).unwrap();
    std::fs::write("fuzz/corpus/dicom_parser/seed_pdata_cecho.bin", &pdata).unwrap();

    // C-STORE-RQ command set (secondary capture) in a P-DATA-TF.
    let store = dicom::build_cstore_rq(
        9,
        "1.2.840.10008.5.1.4.1.1.7",
        "1.2.826.0.1.3680043.9.7.1.1",
        0,
    );
    let pdata2 = dicom::build_pdata(1, true, true, &store).unwrap();
    std::fs::write("fuzz/corpus/dicom_parser/seed_pdata_cstore.bin", &pdata2).unwrap();

    println!("wrote 3 dicom seeds");
}
