//! Signed EL0 driver-package descriptor and fixed-capacity registry.
//!
//! The 64-byte trailer follows the static `AArch64` ELF. NSMF signs the whole
//! package, so routing metadata cannot be changed independently of the code.
//! Compliance: SOC 2 CC6.1/CC8.1, IEC 62304 §5.5.2, UCF SBX-001.

use alloc::string::String;
use alloc::vec::Vec;

pub const DRIVER_TRAILER_BYTES: usize = 64;
pub const DRIVER_ABI_VERSION: u32 = 1;
pub const DRIVER_REGISTRY_CAPACITY: usize = 8;
const MAGIC: &[u8; 8] = b"NXDRV001";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum DriverBusKind {
    I2c = 1,
    Gic = 2,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverDesc {
    pub name: String,
    pub script_id: u32,
    pub bus_kind: DriverBusKind,
    pub bus_name: String,
    pub address: u16,
    pub native_el1: bool,
    pub resident: bool,
    pub irq: bool,
}

impl DriverDesc {
    fn validate(&self) -> Result<(), &'static str> {
        if !valid_name(&self.name) {
            return Err("driver: invalid name");
        }
        if !(32..=63).contains(&self.script_id) {
            return Err("driver: script id must be in 32..63");
        }
        if !valid_bus_name(&self.bus_name) {
            return Err("driver: invalid bus name");
        }
        if self.native_el1 {
            if self.bus_kind != DriverBusKind::Gic || self.bus_name != "gic" {
                return Err("driver: native modules require the GIC interrupt namespace");
            }
            if self.address >= 1020 {
                return Err("driver: invalid GIC interrupt id");
            }
            if !self.resident && !self.irq {
                return Err("driver: native module must be resident and/or IRQ-driven");
            }
        } else {
            if self.bus_kind != DriverBusKind::I2c || self.resident || self.irq {
                return Err("driver: EL0 packages support only one-shot I2C probes");
            }
            if self.address > 0x7f {
                return Err("driver: I2C address must be 7-bit");
            }
        }
        Ok(())
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 24
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn valid_bus_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 8
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn u16_le(bytes: &[u8]) -> u16 {
    u16::from_le_bytes([bytes[0], bytes[1]])
}

fn u32_le(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn text_field(bytes: &[u8]) -> Result<String, &'static str> {
    let len = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let text = core::str::from_utf8(&bytes[..len]).map_err(|_| "driver: text is not UTF-8")?;
    if text.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err("driver: control character in text");
    }
    if bytes[len..].iter().any(|b| *b != 0) {
        return Err("driver: text is not NUL terminated");
    }
    Ok(String::from(text))
}

pub fn parse_package(image: &[u8]) -> Result<DriverDesc, &'static str> {
    if image.len() < DRIVER_TRAILER_BYTES + 4 || &image[..4] != b"\x7fELF" {
        return Err("driver: expected an ELF followed by an NXDRV001 trailer");
    }
    let trailer = &image[image.len() - DRIVER_TRAILER_BYTES..];
    if &trailer[..8] != MAGIC {
        return Err("driver: missing NXDRV001 trailer");
    }
    let bus_kind = match trailer[36] {
        1 => DriverBusKind::I2c,
        2 => DriverBusKind::Gic,
        _ => return Err("driver: unsupported bus kind"),
    };
    let bus_len = usize::from(trailer[37]);
    if bus_len == 0 || bus_len > 8 {
        return Err("driver: invalid bus-name length");
    }
    if u32_le(&trailer[40..44]) != DRIVER_ABI_VERSION {
        return Err("driver: unsupported driver ABI version");
    }
    let flags = u32_le(&trailer[52..56]);
    if flags & !0b111 != 0 || trailer[56..].iter().any(|b| *b != 0) {
        return Err("driver: unsupported flags or reserved trailer bytes");
    }
    let desc = DriverDesc {
        name: text_field(&trailer[8..32])?,
        script_id: u32_le(&trailer[32..36]),
        bus_kind,
        bus_name: text_field(&trailer[44..44 + bus_len])?,
        address: u16_le(&trailer[38..40]),
        native_el1: flags & 1 != 0,
        resident: flags & 2 != 0,
        irq: flags & 4 != 0,
    };
    desc.validate()?;
    Ok(desc)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistryError {
    NameConflict,
    ScriptConflict,
    Full,
}

pub struct DriverRegistry {
    entries: [Option<DriverDesc>; DRIVER_REGISTRY_CAPACITY],
}

impl DriverRegistry {
    pub const fn new() -> Self {
        const EMPTY: Option<DriverDesc> = None;
        Self {
            entries: [EMPTY; DRIVER_REGISTRY_CAPACITY],
        }
    }

    pub fn install(&mut self, desc: DriverDesc) -> Result<(), RegistryError> {
        if let Some(existing) = self.get(&desc.name) {
            if existing.script_id != desc.script_id {
                return Err(RegistryError::NameConflict);
            }
        }
        if let Some(existing) = self.get_by_script(desc.script_id) {
            if existing.name != desc.name {
                return Err(RegistryError::ScriptConflict);
            }
        }
        if let Some(slot) = self.entries.iter_mut().find(|slot| {
            slot.as_ref()
                .is_some_and(|entry| entry.name == desc.name && entry.script_id == desc.script_id)
        }) {
            *slot = Some(desc);
            return Ok(());
        }
        if let Some(slot) = self.entries.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(desc);
            return Ok(());
        }
        Err(RegistryError::Full)
    }

    pub fn remove(&mut self, name: &str) -> bool {
        if let Some(slot) = self
            .entries
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|entry| entry.name == name))
        {
            *slot = None;
            return true;
        }
        false
    }

    pub fn get(&self, name: &str) -> Option<&DriverDesc> {
        self.entries
            .iter()
            .filter_map(Option::as_ref)
            .find(|entry| entry.name == name)
    }

    pub fn get_by_script(&self, script_id: u32) -> Option<&DriverDesc> {
        self.entries
            .iter()
            .filter_map(Option::as_ref)
            .find(|entry| entry.script_id == script_id)
    }

    pub fn matching<'a>(
        &'a self,
        bus_name: &'a str,
        bus_kind: DriverBusKind,
        address: u16,
    ) -> impl Iterator<Item = &'a DriverDesc> {
        self.entries
            .iter()
            .filter_map(Option::as_ref)
            .filter(move |entry| {
                entry.bus_name == bus_name && entry.bus_kind == bus_kind && entry.address == address
            })
    }

    pub fn iter(&self) -> impl Iterator<Item = &DriverDesc> {
        self.entries.iter().filter_map(Option::as_ref)
    }

    pub fn len(&self) -> usize {
        self.entries.iter().filter(|slot| slot.is_some()).count()
    }

    pub fn into_vec(&self) -> Vec<DriverDesc> {
        self.iter().cloned().collect()
    }
}

impl Default for DriverRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PnpEntry {
    name: String,
    present: bool,
}

/// Connection edges for signed one-shot drivers. A continuously present device
/// is launched once; an observed disconnect rearms its next connection.
pub struct PnpTracker {
    entries: [Option<PnpEntry>; DRIVER_REGISTRY_CAPACITY],
}

impl PnpTracker {
    pub const fn new() -> Self {
        const EMPTY: Option<PnpEntry> = None;
        Self {
            entries: [EMPTY; DRIVER_REGISTRY_CAPACITY],
        }
    }

    pub fn observe(&mut self, name: &str, present: bool) -> bool {
        if let Some(entry) = self
            .entries
            .iter_mut()
            .filter_map(Option::as_mut)
            .find(|entry| entry.name == name)
        {
            let launch = present && !entry.present;
            entry.present = present;
            return launch;
        }
        if !present {
            return false;
        }
        if let Some(slot) = self.entries.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(PnpEntry {
                name: String::from(name),
                present: true,
            });
            return true;
        }
        false
    }

    pub fn remove(&mut self, name: &str) {
        if let Some(slot) = self
            .entries
            .iter_mut()
            .find(|slot| slot.as_ref().is_some_and(|entry| entry.name == name))
        {
            *slot = None;
        }
    }

    pub fn clear(&mut self) {
        for slot in &mut self.entries {
            *slot = None;
        }
    }

    pub fn tracked(&self) -> usize {
        self.entries.iter().filter(|slot| slot.is_some()).count()
    }

    pub fn present(&self) -> usize {
        self.entries
            .iter()
            .filter(|slot| slot.as_ref().is_some_and(|entry| entry.present))
            .count()
    }
}

impl Default for PnpTracker {
    fn default() -> Self {
        Self::new()
    }
}
