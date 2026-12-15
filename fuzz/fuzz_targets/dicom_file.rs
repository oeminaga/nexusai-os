#![no_main]

use libfuzzer_sys::fuzz_target;

// The real kernel module (`no_std + alloc`, pure leaf) mounted directly:
// Part 10 file meta, the Implicit VR LE data-set walker behind `scan_keys`,
// the bounded image decoder and the C-FIND identifier parser.  Every byte a
// peer stores or queries with reaches these, so none may panic, recurse
// without a cap or allocate from an unchecked length (IEC 62304 5.5.2,
// IEC 81001-5-1 5.7.3).
#[allow(dead_code)]
#[path = "../../src/kernel/dicom_file.rs"]
mod dicom_file;

fuzz_target!(|data: &[u8]| {
    // 1. A stored file as the device reads it back: header, then the keys.
    let prefix = &data[..data.len().min(dicom_file::META_PREFIX_LEN)];
    if let Ok(meta) = dicom_file::parse_file_meta(prefix, data.len() as u64) {
        let _ = meta.transfer_syntax.len();
        let _ = dicom_file::scan_keys(data, meta.dataset_off as u64);
    }
    // 2. The data-set walker on a raw stream, no header in front.
    let scanned = dicom_file::scan_keys(data, 0);

    // 3. The image decoder on the whole file.
    if let Ok(img) = dicom_file::decode_image(data) {
        let _ = img.to_gray8();
    }

    // 4. A C-FIND identifier, and the matcher over whatever step 2 produced.
    if let Ok(query) = dicom_file::parse_query(data) {
        if let Ok(keys) = &scanned {
            let _ = dicom_file::query_matches(&query, keys);
            let mut collector = dicom_file::Collector::new(query);
            collector.offer(keys, b"NEXUSAI");
            collector.offer(keys, b"NEXUSAI");
            let _ = collector.overflowed();
        }
    }
});
