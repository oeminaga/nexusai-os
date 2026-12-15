#![cfg(feature = "host-unit-tests")]

extern crate alloc;

#[path = "../src/kernel/driver_module.rs"]
mod driver_module;

use driver_module::*;

fn package(name: &str, script_id: u32, bus: &str, address: u16) -> alloc::vec::Vec<u8> {
    let mut image = b"\x7fELFdriver-fixture".to_vec();
    let mut trailer = [0u8; DRIVER_TRAILER_BYTES];
    trailer[..8].copy_from_slice(b"NXDRV001");
    trailer[8..8 + name.len()].copy_from_slice(name.as_bytes());
    trailer[32..36].copy_from_slice(&script_id.to_le_bytes());
    trailer[36] = DriverBusKind::I2c as u8;
    trailer[37] = bus.len() as u8;
    trailer[38..40].copy_from_slice(&address.to_le_bytes());
    trailer[40..44].copy_from_slice(&DRIVER_ABI_VERSION.to_le_bytes());
    trailer[44..44 + bus.len()].copy_from_slice(bus.as_bytes());
    image.extend_from_slice(&trailer);
    image
}

fn desc(name: &str, script_id: u32, bus: &str, address: u16) -> DriverDesc {
    parse_package(&package(name, script_id, bus, address)).unwrap()
}

fn native_package() -> alloc::vec::Vec<u8> {
    let mut image = package("native-irq", 45, "gic", 27);
    let len = image.len();
    image[len - 12..len - 8].copy_from_slice(&0b111u32.to_le_bytes());
    image[len - 28] = DriverBusKind::Gic as u8;
    image
}

#[test]
fn signed_trailer_parses_and_validates() {
    let parsed = desc("tmp102", 40, "i2c1", 0x48);
    assert_eq!(parsed.name, "tmp102");
    assert_eq!(parsed.script_id, 40);
    assert_eq!(parsed.bus_kind, DriverBusKind::I2c);
    assert_eq!(parsed.bus_name, "i2c1");
    assert_eq!(parsed.address, 0x48);
}

#[test]
fn native_resident_irq_flags_parse() {
    let parsed = parse_package(&native_package()).unwrap();
    assert!(parsed.native_el1 && parsed.resident && parsed.irq);
    assert_eq!(parsed.bus_kind, DriverBusKind::Gic);
    assert_eq!(parsed.address, 27);

    let mut wrong_bus = native_package();
    let len = wrong_bus.len();
    wrong_bus[len - 28] = DriverBusKind::I2c as u8;
    assert!(parse_package(&wrong_bus).is_err());
    let mut el0_resident = package("probe", 40, "i2c1", 0x48);
    let len = el0_resident.len();
    el0_resident[len - 12..len - 8].copy_from_slice(&2u32.to_le_bytes());
    assert!(parse_package(&el0_resident).is_err());
}

#[test]
fn malformed_packages_are_refused() {
    assert!(parse_package(b"not an elf").is_err());
    assert!(parse_package(&package("tmp102", 40, "i2c1", 0x80)).is_err());
    assert!(parse_package(&package("tmp102", 1, "i2c1", 0x48)).is_err());
    assert!(parse_package(&package("Bad Name", 40, "i2c1", 0x48)).is_err());
    let mut bad = package("tmp102", 40, "i2c1", 0x48);
    let len = bad.len();
    bad[len - 1] = 1;
    assert!(parse_package(&bad).is_err());
    let mut abi = package("tmp102", 40, "i2c1", 0x48);
    let len = abi.len();
    abi[len - 24..len - 20].copy_from_slice(&99u32.to_le_bytes());
    assert!(parse_package(&abi).is_err());
}

#[test]
fn registry_replaces_only_the_same_identity() {
    let mut registry = DriverRegistry::new();
    registry.install(desc("tmp102", 40, "i2c1", 0x48)).unwrap();
    registry.install(desc("tmp102", 40, "i2c3", 0x48)).unwrap();
    assert_eq!(registry.len(), 1);
    assert_eq!(registry.get("tmp102").unwrap().bus_name, "i2c3");
    assert_eq!(
        registry.install(desc("tmp102", 41, "i2c1", 0x48)),
        Err(RegistryError::NameConflict)
    );
    assert_eq!(
        registry.install(desc("other", 40, "i2c1", 0x48)),
        Err(RegistryError::ScriptConflict)
    );
}

#[test]
fn matching_and_removal_are_deterministic() {
    let mut registry = DriverRegistry::new();
    registry.install(desc("tmp102", 40, "i2c1", 0x48)).unwrap();
    registry.install(desc("other", 41, "i2c1", 0x50)).unwrap();
    assert_eq!(registry.iter().count(), 2);
    assert_eq!(registry.into_vec().len(), 2);
    let matches: alloc::vec::Vec<_> = registry
        .matching("i2c1", DriverBusKind::I2c, 0x48)
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(matches, ["tmp102"]);
    assert_eq!(
        registry.matching("i2c1", DriverBusKind::I2c, 0x49).count(),
        0
    );
    assert!(registry.remove("tmp102"));
    assert!(!registry.remove("tmp102"));
    assert_eq!(registry.len(), 1);
}

#[test]
fn registry_capacity_is_bounded() {
    let mut registry = DriverRegistry::new();
    for index in 0..DRIVER_REGISTRY_CAPACITY {
        registry
            .install(desc(
                &alloc::format!("d{index}"),
                32 + index as u32,
                "i2c1",
                0x48,
            ))
            .unwrap();
    }
    assert_eq!(
        registry.install(desc("overflow", 63, "i2c1", 0x48)),
        Err(RegistryError::Full)
    );
}

#[test]
fn pnp_launches_once_per_connection_and_rearms_after_disconnect() {
    let mut tracker = PnpTracker::new();
    assert!(!tracker.observe("tmp102", false));
    assert!(tracker.observe("tmp102", true));
    assert!(!tracker.observe("tmp102", true));
    assert_eq!(tracker.tracked(), 1);
    assert_eq!(tracker.present(), 1);

    assert!(!tracker.observe("tmp102", false));
    assert_eq!(tracker.present(), 0);
    assert!(tracker.observe("tmp102", true));
    tracker.remove("tmp102");
    assert_eq!(tracker.tracked(), 0);
    assert!(tracker.observe("tmp102", true));
    tracker.clear();
    assert_eq!(tracker.tracked(), 0);
}
