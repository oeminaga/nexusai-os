#![cfg(feature = "host-unit-tests")]

extern crate alloc;

#[path = "../src/kernel/el1_module.rs"]
mod el1_module;

use el1_module::*;

fn put16(image: &mut [u8], offset: usize, value: u16) {
    image[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(image: &mut [u8], offset: usize, value: u32) {
    image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(image: &mut [u8], offset: usize, value: u64) {
    image[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn fixture() -> alloc::vec::Vec<u8> {
    let mut image = alloc::vec![0u8; 0x4000];
    image[..4].copy_from_slice(b"\x7fELF");
    image[4] = 2;
    image[5] = 1;
    put16(&mut image, 16, 2);
    put16(&mut image, 18, 183);
    put64(&mut image, 32, 64);
    put64(&mut image, 40, 0x3000);
    put16(&mut image, 54, 56);
    put16(&mut image, 56, 1);
    put16(&mut image, 58, 64);
    put16(&mut image, 60, 3);

    put32(&mut image, 64, 1);
    put32(&mut image, 68, 5);
    put64(&mut image, 72, 0x1000);
    put64(&mut image, 80, EL1_MODULE_ALIAS_BASE as u64);
    put64(&mut image, 88, EL1_MODULE_ALIAS_BASE as u64);
    put64(&mut image, 96, 0x100);
    put64(&mut image, 104, 0x100);
    put64(&mut image, 112, 0x1000);

    let names = b"\0nx_module_init\0nx_module_irq\0nx_module_poll\0nx_module_deinit\0";
    image[0x2000..0x2000 + names.len()].copy_from_slice(names);
    let symbols = [(0, 0x10), (1, 0x20), (16, 0x30), (30, 0x40), (45, 0x50)];
    for (index, (name, value)) in symbols.iter().enumerate() {
        let offset = 0x2100 + index * 24;
        put32(&mut image, offset, *name);
        put64(&mut image, offset + 8, EL1_MODULE_ALIAS_BASE as u64 + value);
    }

    put32(&mut image, 0x3000 + 4, 2);
    put64(&mut image, 0x3000 + 24, 0x2100);
    put64(&mut image, 0x3000 + 32, 5 * 24);
    put32(&mut image, 0x3000 + 40, 2);
    put64(&mut image, 0x3000 + 56, 24);

    put32(&mut image, 0x3080 + 4, 3);
    put64(&mut image, 0x3080 + 24, 0x2000);
    put64(&mut image, 0x3080 + 32, names.len() as u64);
    image
}

#[test]
fn native_symbols_and_segments_parse() {
    let metadata = parse(&fixture(), true, true).unwrap();
    assert_eq!(metadata.init, EL1_MODULE_ALIAS_BASE + 0x20);
    assert_eq!(metadata.irq, Some(EL1_MODULE_ALIAS_BASE + 0x30));
    assert_eq!(metadata.poll, Some(EL1_MODULE_ALIAS_BASE + 0x40));
    assert_eq!(metadata.deinit, EL1_MODULE_ALIAS_BASE + 0x50);
    assert_eq!(metadata.segments.len(), 1);
    assert!(!metadata.segments[0].writable);
}

#[test]
fn out_of_window_segment_is_refused() {
    let mut image = fixture();
    put64(&mut image, 80, 0x1000);
    assert!(parse(&image, true, true).is_err());
}

#[test]
fn missing_required_lifecycle_symbols_are_refused() {
    let mut image = fixture();
    put32(&mut image, 0x2100 + 4 * 24, 0);
    assert!(parse(&image, true, true).is_err());
}

#[test]
fn optional_entries_are_only_required_when_enabled() {
    let image = fixture();
    assert!(parse(&image, false, false).is_ok());
}
