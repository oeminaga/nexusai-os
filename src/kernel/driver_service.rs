//! Install, discover and execute signed EL0 and native EL1 driver modules.
//!
//! EL0 hardware access is bounded by the signed descriptor AND the enabled-bus
//! policy, not merely by possession of an ELF file. Native modules are fully
//! privileged; el1_service owns their resident, IRQ and unload lifecycle.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use spin::Mutex;

use super::driver_module::{
    parse_package, DriverBusKind, DriverDesc, DriverRegistry, PnpTracker, RegistryError,
};
use super::sandbox::capability::{self, Capability, CapabilitySet};
use super::sandbox::manifest;

#[cfg(all(feature = "driver-test-device", feature = "soc-rk3588"))]
compile_error!("driver-test-device is a QEMU-only fixture and must never reach a board image");

const DRIVER_DIR: &str = "/opt/nxdrivers";
const DRIVER_PACKAGE_MAX: usize = 4 * 1024 * 1024 + super::driver_module::DRIVER_TRAILER_BYTES;
const PNP_PERIOD_MS: u64 = 2_000;
pub const DRIVER_TEST_BUS: &str = "virtual0";
pub const DRIVER_TEST_ADDRESS: u16 = 0x48;

static REGISTRY: Mutex<DriverRegistry> = Mutex::new(DriverRegistry::new());
static PNP_TRACKER: Mutex<PnpTracker> = Mutex::new(PnpTracker::new());
static PNP_ENABLED: AtomicBool = AtomicBool::new(true);
static PNP_LAST_POLL: AtomicU64 = AtomicU64::new(0);
static PNP_POLLS: AtomicU32 = AtomicU32::new(0);
static PNP_LAUNCHES: AtomicU32 = AtomicU32::new(0);
static PNP_ERRORS: AtomicU32 = AtomicU32::new(0);
#[cfg(feature = "driver-test-device")]
static TEST_REGISTERS: Mutex<[u8; 256]> = Mutex::new([0u8; 256]);
#[cfg(feature = "driver-test-device")]
static TEST_ATTACHED: AtomicBool = AtomicBool::new(true);

fn audit(
    action: super::audit::AuditAction,
    resource: &'static str,
    result: super::audit::AuditResult,
    bytes: &[u8],
) {
    super::audit::audit_log(0, action, resource, result, super::crypto::crc32(bytes));
}

fn registry_error(error: RegistryError) -> &'static str {
    match error {
        RegistryError::NameConflict => "driver: name already belongs to another script id",
        RegistryError::ScriptConflict => "driver: script id already belongs to another driver",
        RegistryError::Full => "driver: registry is full",
    }
}

fn manifest_error(error: manifest::ManifestError) -> &'static str {
    match error {
        manifest::ManifestError::Malformed => "driver: malformed NSMF manifest",
        manifest::ManifestError::TrustAnchorMissing => {
            "driver: sandbox signing trust anchor is missing"
        }
        manifest::ManifestError::InvalidSignature => "driver: manifest signature is invalid",
        manifest::ManifestError::ReplayedVersion => "driver: manifest version is a replay/rollback",
        manifest::ManifestError::InvalidScriptId => "driver: manifest script id is invalid",
        manifest::ManifestError::RegistryFull => "driver: capability registry is full",
    }
}

fn preflight_registry(desc: &DriverDesc) -> Result<(), &'static str> {
    let registry = REGISTRY.lock();
    if let Some(existing) = registry.get(&desc.name) {
        if existing.script_id != desc.script_id {
            return Err(registry_error(RegistryError::NameConflict));
        }
    }
    if let Some(existing) = registry.get_by_script(desc.script_id) {
        if existing.name != desc.name {
            return Err(registry_error(RegistryError::ScriptConflict));
        }
    } else if capability::is_registered(desc.script_id) {
        return Err("driver: script id is already granted to an app");
    }
    if registry.get(&desc.name).is_none()
        && registry.get_by_script(desc.script_id).is_none()
        && registry.len() >= super::driver_module::DRIVER_REGISTRY_CAPACITY
    {
        return Err(registry_error(RegistryError::Full));
    }
    Ok(())
}

/// A driver's name in the table of script ids it shares with the apps.
fn id_owner(name: &str) -> String {
    alloc::format!("driver:{name}")
}

/// After the grant is installed; the checks before that already refused an
/// id somebody holds (2026-12-24).
fn claim(desc: &DriverDesc) -> Result<(), &'static str> {
    super::app_ids::claim_id(desc.script_id, &id_owner(&desc.name))
        .map_err(|_| "driver: script id is already granted to an app")
}

pub fn install(package: &[u8], manifest_bytes: &[u8]) -> Result<DriverDesc, &'static str> {
    let desc = match parse_package(package) {
        Ok(desc) => desc,
        Err(error) => {
            audit(
                super::audit::AuditAction::ConfigChange,
                "driver_install",
                super::audit::AuditResult::Failure,
                package,
            );
            return Err(error);
        }
    };
    let result = install_inner(&desc, package, manifest_bytes);
    audit(
        super::audit::AuditAction::ConfigChange,
        "driver_install",
        if result.is_ok() {
            super::audit::AuditResult::Success
        } else {
            super::audit::AuditResult::Failure
        },
        desc.name.as_bytes(),
    );
    if result.is_ok() && !desc.native_el1 && pnp_enabled() {
        PNP_TRACKER.lock().remove(&desc.name);
        // Do not enter EL0 from inside install/restore. The main loop performs
        // discovery after the command and its FS/SSH call stack have returned.
        PNP_LAST_POLL.store(0, Ordering::Relaxed);
    }
    result
}

pub struct PnpStatus {
    pub enabled: bool,
    pub tracked: usize,
    pub present: usize,
    pub polls: u32,
    pub launches: u32,
    pub errors: u32,
}

pub fn pnp_enabled() -> bool {
    PNP_ENABLED.load(Ordering::Relaxed)
}

pub fn set_pnp(enabled: bool) {
    let previous = PNP_ENABLED.swap(enabled, Ordering::Relaxed);
    if previous != enabled {
        PNP_TRACKER.lock().clear();
        PNP_LAST_POLL.store(0, Ordering::Relaxed);
    }
    audit(
        super::audit::AuditAction::ConfigChange,
        "driver_pnp",
        super::audit::AuditResult::Success,
        if enabled {
            b"on".as_slice()
        } else {
            b"off".as_slice()
        },
    );
}

pub fn pnp_status() -> PnpStatus {
    let tracker = PNP_TRACKER.lock();
    PnpStatus {
        enabled: pnp_enabled(),
        tracked: tracker.tracked(),
        present: tracker.present(),
        polls: PNP_POLLS.load(Ordering::Relaxed),
        launches: PNP_LAUNCHES.load(Ordering::Relaxed),
        errors: PNP_ERRORS.load(Ordering::Relaxed),
    }
}

fn install_inner(
    desc: &DriverDesc,
    package: &[u8],
    manifest_bytes: &[u8],
) -> Result<DriverDesc, &'static str> {
    if desc.native_el1 {
        // Before its code is mapped and started: an id somebody holds must
        // not be found out about afterwards (2026-12-24).
        super::app_ids::may_claim(desc.script_id, &id_owner(&desc.name))
            .map_err(|_| "driver: script id is already granted to an app")?;
        let installed = super::el1_service::install(desc.clone(), package, manifest_bytes)?;
        claim(desc)?;
        return Ok(installed);
    }
    preflight_registry(desc)?;
    if manifest_bytes.len() < 52 {
        return Err("driver: malformed NSMF manifest");
    }
    let manifest_script_id = u32::from_le_bytes([
        manifest_bytes[12],
        manifest_bytes[13],
        manifest_bytes[14],
        manifest_bytes[15],
    ]);
    if manifest_script_id != desc.script_id {
        return Err("driver: descriptor and manifest script ids differ");
    }
    if manifest_bytes[20..52] != super::crypto::sha256(package) {
        return Err("driver: package hash does not match its manifest");
    }
    let caps_bits = u32::from_le_bytes([
        manifest_bytes[16],
        manifest_bytes[17],
        manifest_bytes[18],
        manifest_bytes[19],
    ]);
    if !CapabilitySet::from_bits(caps_bits).contains(Capability::HwBus) {
        return Err("driver: signed grant must include hw-bus");
    }
    let (script_id, _) = manifest::install(manifest_bytes).map_err(manifest_error)?;
    if script_id != desc.script_id {
        return Err("driver: descriptor and manifest script ids differ");
    }
    capability::verify_source_hash(script_id, package)
        .map_err(|_| "driver: package hash does not match its manifest")?;
    claim(desc)?;
    REGISTRY
        .lock()
        .install(desc.clone())
        .map_err(registry_error)?;
    Ok(desc.clone())
}

pub fn list() -> Vec<DriverDesc> {
    let mut drivers = REGISTRY.lock().into_vec();
    drivers.extend(super::el1_service::list());
    drivers
}

pub fn remove(name: &str) -> Result<(), &'static str> {
    if let Some(desc) = super::el1_service::list()
        .iter()
        .find(|desc| desc.name == name)
    {
        super::el1_service::remove(name)?;
        super::app_ids::release_id(desc.script_id, &id_owner(name));
        audit(
            super::audit::AuditAction::ConfigChange,
            "driver_remove",
            super::audit::AuditResult::Success,
            name.as_bytes(),
        );
        return Ok(());
    }
    let script_id = {
        let mut registry = REGISTRY.lock();
        let Some(desc) = registry.get(name) else {
            return Err("driver: no such installed driver");
        };
        let script_id = desc.script_id;
        registry.remove(name);
        script_id
    };
    capability::revoke_script(script_id);
    super::app_ids::release_id(script_id, &id_owner(name));
    PNP_TRACKER.lock().remove(name);
    audit(
        super::audit::AuditAction::ConfigChange,
        "driver_remove",
        super::audit::AuditResult::Success,
        name.as_bytes(),
    );
    Ok(())
}

fn valid_public_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 24
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn read_named(path: &str, maximum: usize) -> Result<Vec<u8>, &'static str> {
    let (_, size) = super::fs::stat_path(path).map_err(|_| "driver: required file is missing")?;
    if size == 0 || size > maximum as u64 {
        return Err("driver: required file has an invalid size");
    }
    let mut bytes = alloc::vec![0u8; size as usize];
    let read = super::fs::read_file_path(path, &mut bytes)
        .map_err(|_| "driver: required file could not be read")?;
    if read != bytes.len() {
        return Err("driver: short required-file read");
    }
    Ok(bytes)
}

pub fn install_named(name: &str) -> Result<DriverDesc, &'static str> {
    if !valid_public_name(name) {
        return Err("driver: invalid name");
    }
    let package = read_named(
        &alloc::format!("{DRIVER_DIR}/{name}.nxdrv"),
        DRIVER_PACKAGE_MAX,
    )?;
    if package.len() < 4 || &package[..4] != b"\x7fELF" {
        super::console_log::status_note(&alloc::format!(
            "driver: {} malformed package len={} prefix={:02x?}",
            super::private_line::shown(name),
            package.len(),
            &package[..package.len().min(4)]
        ));
    }
    let desc = parse_package(&package)?;
    if desc.name != name {
        return Err("driver: package filename and signed descriptor name differ");
    }
    let manifest = read_named(&alloc::format!("{DRIVER_DIR}/{name}.nsmf"), 116)?;
    install(&package, &manifest)
}

pub fn restore() -> (usize, usize) {
    let Some(inode) = super::fs::resolve_path(DRIVER_DIR).ok().flatten() else {
        return (0, 0);
    };
    let mut entries = [super::fs::DirListEntry::empty(); 64];
    let Ok(count) = super::fs::list_dir(inode, &mut entries) else {
        return (0, 1);
    };
    let mut installed = 0;
    let mut failed = 0;
    for entry in entries.iter().take(count) {
        let name = &entry.name[..entry.name_len as usize];
        let Ok(name) = core::str::from_utf8(name) else {
            failed += 1;
            continue;
        };
        let Some(name) = name.strip_suffix(".nxdrv") else {
            continue;
        };
        if !valid_public_name(name) {
            failed += 1;
            continue;
        }
        match install_named(name) {
            Ok(_) => installed += 1,
            Err(error) => {
                failed += 1;
                super::console_log::status_note(&alloc::format!(
                    "nexusai: driver restore {name} failed: {error}"
                ));
            }
        }
    }
    (installed, failed)
}

fn package_path(desc: &DriverDesc) -> String {
    alloc::format!("{DRIVER_DIR}/{}.nxdrv", desc.name)
}

pub fn run(name: &str) -> Result<(super::process::Pid, i64), &'static str> {
    if super::el1_service::list()
        .iter()
        .any(|desc| desc.name == name)
    {
        return super::el1_service::run(name);
    }
    let desc = REGISTRY
        .lock()
        .get(name)
        .cloned()
        .ok_or("driver: no such installed driver")?;
    run_desc(&desc)
}

fn run_desc(desc: &DriverDesc) -> Result<(super::process::Pid, i64), &'static str> {
    let path = package_path(desc);
    let (_, size) = super::fs::stat_path(&path).map_err(|_| "driver: package file is missing")?;
    if size == 0 || size > DRIVER_PACKAGE_MAX as u64 {
        return Err("driver: package file has an invalid size");
    }
    let mut image = alloc::vec![0u8; size as usize];
    let read = super::fs::read_file_path(&path, &mut image)
        .map_err(|_| "driver: could not read package file")?;
    if read != image.len() {
        return Err("driver: short package read");
    }
    let address = alloc::format!("{:#x}", desc.address);
    let args = [path.as_str(), desc.bus_name.as_str(), address.as_str()];
    super::process_launch::execute_driver_with_args(&image, &args, desc.script_id)
}

pub struct ProbeResult {
    pub driver: String,
    pub address: u16,
    pub pid: super::process::Pid,
    pub status: i64,
}

pub fn scan(bus_name: &str) -> Result<Vec<ProbeResult>, &'static str> {
    if bus_name == "gic" {
        return Ok(super::el1_service::list()
            .into_iter()
            .map(|desc| ProbeResult {
                driver: desc.name,
                address: desc.address,
                pid: 0,
                status: 0,
            })
            .collect());
    }
    let drivers: Vec<DriverDesc> = REGISTRY
        .lock()
        .iter()
        .filter(|desc| desc.bus_name == bus_name && desc.bus_kind == DriverBusKind::I2c)
        .cloned()
        .collect();
    let mut results = Vec::new();
    for desc in drivers {
        if !address_present(bus_name, desc.address)? {
            PNP_TRACKER.lock().observe(&desc.name, false);
            continue;
        }
        PNP_TRACKER.lock().observe(&desc.name, true);
        let (pid, status) = run_desc(&desc)?;
        results.push(ProbeResult {
            driver: desc.name,
            address: desc.address,
            pid,
            status,
        });
    }
    Ok(results)
}

#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "rtc-hym8563"
    )
))]
fn hardware_present(bus_name: &str, address: u16) -> Result<bool, &'static str> {
    let address = u8::try_from(address).map_err(|_| "driver: invalid I2C address")?;
    super::hw_bus::i2c(bus_name, |bus| {
        Ok::<bool, crate::drivers::i2c_rk3588::I2cError>(bus.write(address, &[]).is_ok())
    })
    .map_err(|_| "driver: I2C probe failed (check bus enable and ownership)")
}

#[cfg(not(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "rtc-hym8563"
    )
)))]
fn hardware_present(_bus_name: &str, _address: u16) -> Result<bool, &'static str> {
    Err("driver: I2C hardware is not built into this image")
}

fn address_present(bus_name: &str, address: u16) -> Result<bool, &'static str> {
    #[cfg(feature = "driver-test-device")]
    if bus_name == DRIVER_TEST_BUS {
        return Ok(address == DRIVER_TEST_ADDRESS && TEST_ATTACHED.load(Ordering::Relaxed));
    }
    hardware_present(bus_name, address)
}

fn auto_probe(desc: &DriverDesc) {
    match address_present(&desc.bus_name, desc.address) {
        Ok(present) => {
            if !PNP_TRACKER.lock().observe(&desc.name, present) {
                return;
            }
            PNP_LAUNCHES.fetch_add(1, Ordering::Relaxed);
            // Background discovery has no requesting console. Discard module
            // stdout so it cannot corrupt an interactive SSH exec or binary
            // SFTP stream; the structured result below is the operator signal.
            let capture = !crate::drivers::uart::is_intercept_active();
            if capture {
                crate::drivers::uart::intercept_begin();
            }
            let result = run_desc(desc);
            if capture {
                let _ = crate::drivers::uart::intercept_end();
            }
            match result {
                Ok((pid, status)) => {
                    if status != 0 {
                        PNP_ERRORS.fetch_add(1, Ordering::Relaxed);
                    }
                    super::console_log::status_note(&alloc::format!(
                        "nexusai: driver pnp {} pid={pid} address={:#04x} exited status={status}",
                        desc.name,
                        desc.address
                    ));
                }
                Err(error) => {
                    PNP_ERRORS.fetch_add(1, Ordering::Relaxed);
                    super::console_log::status_note(&alloc::format!(
                        "nexusai: driver pnp {} failed: {error}",
                        desc.name
                    ));
                }
            }
        }
        Err(_) => {
            PNP_ERRORS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub fn tick() {
    if !pnp_enabled() {
        return;
    }
    let now = super::wallclock::monotonic_ms();
    let previous = PNP_LAST_POLL.load(Ordering::Relaxed);
    if now.saturating_sub(previous) < PNP_PERIOD_MS {
        return;
    }
    PNP_LAST_POLL.store(now, Ordering::Relaxed);
    let drivers = REGISTRY.lock().into_vec();
    if drivers.is_empty() {
        return;
    }
    PNP_POLLS.fetch_add(1, Ordering::Relaxed);
    for desc in &drivers {
        auto_probe(desc);
    }
}

#[cfg(feature = "driver-test-device")]
pub fn test_set_attached(attached: bool) {
    TEST_ATTACHED.store(attached, Ordering::Relaxed);
}

fn current_process_script() -> u32 {
    super::process::with_process(super::process::current_pid(), |process| {
        process.sandbox_script_id
    })
    .unwrap_or(capability::NO_SCRIPT)
}

fn descriptor_allows(
    script_id: u32,
    bus_name: &str,
    address: u16,
) -> Result<DriverDesc, &'static str> {
    let desc = REGISTRY
        .lock()
        .get_by_script(script_id)
        .cloned()
        .ok_or("driver: active process is not an installed driver")?;
    if desc.bus_name != bus_name || desc.address != address {
        audit(
            super::audit::AuditAction::CapabilityDeny,
            "driver_i2c_scope",
            super::audit::AuditResult::Denied,
            bus_name.as_bytes(),
        );
        return Err("driver: transfer is outside the signed bus/address scope");
    }
    Ok(desc)
}

#[cfg(feature = "driver-test-device")]
fn test_transfer(address: u16, write: &[u8], read: &mut [u8]) -> Result<usize, &'static str> {
    if address != DRIVER_TEST_ADDRESS || write.len() > 3 {
        return Err("driver: virtual device refused the transfer");
    }
    let mut registers = TEST_REGISTERS.lock();
    let register = write.first().copied().unwrap_or(0) as usize;
    if write.len() > 1 {
        for (index, value) in write[1..].iter().enumerate() {
            registers[(register + index) & 0xff] = *value;
        }
    }
    for (index, value) in read.iter_mut().enumerate() {
        *value = registers[(register + index) & 0xff];
    }
    Ok(read.len())
}

#[cfg(not(feature = "driver-test-device"))]
fn test_transfer(_address: u16, _write: &[u8], _read: &mut [u8]) -> Result<usize, &'static str> {
    Err("driver: no virtual test device in this image")
}

#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "rtc-hym8563"
    )
))]
fn hardware_transfer(
    bus_name: &str,
    address: u16,
    write: &[u8],
    read: &mut [u8],
) -> Result<usize, &'static str> {
    let address = u8::try_from(address).map_err(|_| "driver: invalid I2C address")?;
    super::hw_bus::i2c(bus_name, |bus| {
        if !read.is_empty() && write.is_empty() {
            bus.read(address, read).map(|()| read.len())
        } else if !read.is_empty() {
            bus.write_read(address, write, read).map(|()| read.len())
        } else {
            bus.write(address, write).map(|()| 0)
        }
    })
    .map_err(|_| "driver: I2C transfer failed")
}

#[cfg(not(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "rtc-hym8563"
    )
)))]
fn hardware_transfer(
    _bus_name: &str,
    _address: u16,
    _write: &[u8],
    _read: &mut [u8],
) -> Result<usize, &'static str> {
    Err("driver: I2C hardware is not built into this image")
}

pub fn i2c_transfer(
    bus_name: &str,
    address: u16,
    write: &[u8],
    read: &mut [u8],
) -> Result<usize, &'static str> {
    let script_id = current_process_script();
    if !capability::check_for_script(script_id, Capability::HwBus) {
        audit(
            super::audit::AuditAction::CapabilityDeny,
            "driver_i2c_capability",
            super::audit::AuditResult::Denied,
            &script_id.to_le_bytes(),
        );
        return Err("driver: hw-bus capability denied");
    }
    if write.len() > 3 || read.len() > 256 || (write.is_empty() && read.is_empty()) {
        return Err("driver: invalid transfer shape");
    }
    descriptor_allows(script_id, bus_name, address)?;
    let result = if bus_name == DRIVER_TEST_BUS {
        test_transfer(address, write, read)
    } else {
        hardware_transfer(bus_name, address, write, read)
    };
    audit(
        if write.is_empty() || !read.is_empty() {
            super::audit::AuditAction::DataRead
        } else {
            super::audit::AuditAction::ConfigChange
        },
        "driver_i2c",
        if result.is_ok() {
            super::audit::AuditResult::Success
        } else {
            super::audit::AuditResult::Failure
        },
        bus_name.as_bytes(),
    );
    result
}
