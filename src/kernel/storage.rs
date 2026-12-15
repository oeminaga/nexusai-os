use crate::drivers::pci;
use crate::kernel::fs;
use core::cell::UnsafeCell;

pub const MAX_STORAGE_DEVICES: usize = 4;
pub const MAX_STORAGE_EVENTS: usize = 16;
const MAX_DEVICE_NAME: usize = 12;
const MOUNT_PREFIX: &[u8] = b"/mnt/";

const PCI_STORAGE_CLASS: u8 = 0x01;
const PCI_USB_CLASS: u8 = 0x0C;
const PCI_USB_SUBCLASS: u8 = 0x03;
const PCI_USB_XHCI_PROGIF: u8 = 0x30;
const VIRTIO_PCI_VENDOR_ID: u16 = 0x1AF4;
const VIRTIO_BLK_TRANSITIONAL_DEVICE_ID: u16 = 0x1001;
const VIRTIO_BLK_MODERN_DEVICE_ID: u16 = 0x1042;

#[derive(Copy, Clone)]
pub enum StorageError {
    InvalidName,
    InvalidSize,
    AlreadyExists,
    NoSlot,
    NotFound,
    NotAttached,
    AlreadyMounted,
    NotMounted,
    Busy,
    FsFailure,
    ManagedDevice,
}

#[derive(Copy, Clone)]
pub enum DeviceKind {
    Simulated,
    VirtioBlk,
    Nvme,
    Sata,
    Ide,
    Scsi,
    Sas,
    Ata,
    Raid,
    UsbXhci,
    StorageOther,
}

#[derive(Copy, Clone)]
pub enum DeviceTransport {
    Virtual,
    Pci,
}

#[derive(Copy, Clone)]
pub struct DeviceSnapshot {
    pub name_len: u8,
    pub name: [u8; MAX_DEVICE_NAME],
    pub attached: bool,
    pub mounted: bool,
    pub removable: bool,
    pub capacity_kb: u32,
    pub kind: DeviceKind,
    pub transport: DeviceTransport,
    pub pci_bus: u8,
    pub pci_device: u8,
    pub pci_function: u8,
}

#[derive(Copy, Clone)]
pub enum StorageEventKind {
    Attached,
    Mounted,
    Unmounted,
    Detached,
}

#[derive(Copy, Clone)]
pub struct StorageEventSnapshot {
    pub seq: u32,
    pub kind: StorageEventKind,
    pub name_len: u8,
    pub name: [u8; MAX_DEVICE_NAME],
}

impl StorageEventSnapshot {
    pub const fn empty() -> Self {
        Self {
            seq: 0,
            kind: StorageEventKind::Attached,
            name_len: 0,
            name: [0; MAX_DEVICE_NAME],
        }
    }
}

impl DeviceSnapshot {
    pub const fn empty() -> Self {
        Self {
            name_len: 0,
            name: [0; MAX_DEVICE_NAME],
            attached: false,
            mounted: false,
            removable: false,
            capacity_kb: 0,
            kind: DeviceKind::Simulated,
            transport: DeviceTransport::Virtual,
            pci_bus: 0,
            pci_device: 0,
            pci_function: 0,
        }
    }
}

#[derive(Copy, Clone)]
struct DeviceEntry {
    name_len: u8,
    name: [u8; MAX_DEVICE_NAME],
    attached: bool,
    mounted: bool,
    removable: bool,
    capacity_kb: u32,
    kind: DeviceKind,
    transport: DeviceTransport,
    pci_bus: u8,
    pci_device: u8,
    pci_function: u8,
    discovered: bool,
}

impl DeviceEntry {
    const fn empty() -> Self {
        Self {
            name_len: 0,
            name: [0; MAX_DEVICE_NAME],
            attached: false,
            mounted: false,
            removable: false,
            capacity_kb: 0,
            kind: DeviceKind::Simulated,
            transport: DeviceTransport::Virtual,
            pci_bus: 0,
            pci_device: 0,
            pci_function: 0,
            discovered: false,
        }
    }
}

struct StorageState {
    devices: [DeviceEntry; MAX_STORAGE_DEVICES],
    events: [StorageEventSnapshot; MAX_STORAGE_EVENTS],
    event_head: usize,
    event_count: usize,
    event_next_seq: u32,
}

impl StorageState {
    const fn new() -> Self {
        Self {
            devices: [DeviceEntry::empty(); MAX_STORAGE_DEVICES],
            events: [StorageEventSnapshot::empty(); MAX_STORAGE_EVENTS],
            event_head: 0,
            event_count: 0,
            event_next_seq: 1,
        }
    }

    fn find_index(&self, name: &[u8]) -> Option<usize> {
        self.devices.iter().position(|entry| {
            entry.attached
                && entry.name_len as usize == name.len()
                && entry.name[..name.len()] == *name
        })
    }

    fn free_index(&self) -> Option<usize> {
        self.devices.iter().position(|entry| !entry.attached)
    }

    fn push_event(&mut self, kind: StorageEventKind, name: &[u8]) {
        let mut event = StorageEventSnapshot::empty();
        event.seq = self.event_next_seq;
        self.event_next_seq = self.event_next_seq.wrapping_add(1);
        event.kind = kind;
        event.name_len = name.len() as u8;
        event.name[..name.len()].copy_from_slice(name);

        self.events[self.event_head] = event;
        self.event_head = (self.event_head + 1) % MAX_STORAGE_EVENTS;
        if self.event_count < MAX_STORAGE_EVENTS {
            self.event_count += 1;
        }
    }
}

struct GlobalStorage {
    inner: UnsafeCell<StorageState>,
}

unsafe impl Sync for GlobalStorage {}

impl GlobalStorage {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(StorageState::new()),
        }
    }

    fn with_mut<R>(&self, f: impl FnOnce(&mut StorageState) -> R) -> R {
        let state = unsafe { &mut *self.inner.get() };
        f(state)
    }

    fn with_ref<R>(&self, f: impl FnOnce(&StorageState) -> R) -> R {
        let state = unsafe { &*self.inner.get() };
        f(state)
    }
}

static STORAGE: GlobalStorage = GlobalStorage::new();

fn kind_prefix(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Simulated => "sim",
        DeviceKind::VirtioBlk => "vblk",
        DeviceKind::Nvme => "nvme",
        DeviceKind::Sata => "sata",
        DeviceKind::Ide => "ide",
        DeviceKind::Scsi => "scsi",
        DeviceKind::Sas => "sas",
        DeviceKind::Ata => "ata",
        DeviceKind::Raid => "raid",
        DeviceKind::UsbXhci => "xhci",
        DeviceKind::StorageOther => "disk",
    }
}

fn classify_pci_device(device: pci::PciDevice) -> Option<DeviceKind> {
    if device.vendor_id == VIRTIO_PCI_VENDOR_ID
        && (device.device_id == VIRTIO_BLK_TRANSITIONAL_DEVICE_ID
            || device.device_id == VIRTIO_BLK_MODERN_DEVICE_ID)
    {
        return Some(DeviceKind::VirtioBlk);
    }

    if device.class_code == PCI_STORAGE_CLASS {
        return Some(match device.subclass {
            0x01 => DeviceKind::Ide,
            0x04 => DeviceKind::Raid,
            0x05 => DeviceKind::Ata,
            0x06 => DeviceKind::Sata,
            0x07 => DeviceKind::Sas,
            0x08 => DeviceKind::Nvme,
            0x00 => DeviceKind::Scsi,
            _ => DeviceKind::StorageOther,
        });
    }

    if device.class_code == PCI_USB_CLASS && device.subclass == PCI_USB_SUBCLASS {
        let prog_if = device.read_u8(0x09);
        if prog_if == PCI_USB_XHCI_PROGIF {
            return Some(DeviceKind::UsbXhci);
        }
    }

    None
}

fn make_device_name(
    kind: DeviceKind,
    index: usize,
    out: &mut [u8; MAX_DEVICE_NAME],
) -> Option<usize> {
    let prefix = kind_prefix(kind).as_bytes();
    let digit = if index < 10 {
        b'0' + index as u8
    } else {
        return None;
    };
    if prefix.len() + 1 > out.len() {
        return None;
    }
    out[..prefix.len()].copy_from_slice(prefix);
    out[prefix.len()] = digit;
    Some(prefix.len() + 1)
}

fn add_or_update_discovered_device(
    state: &mut StorageState,
    name: &[u8],
    kind: DeviceKind,
    address: pci::PciAddress,
) -> Result<(), StorageError> {
    if let Some(index) = state.find_index(name) {
        let entry = &mut state.devices[index];
        entry.attached = true;
        entry.discovered = true;
        entry.removable = false;
        entry.kind = kind;
        entry.transport = DeviceTransport::Pci;
        entry.pci_bus = address.bus;
        entry.pci_device = address.device;
        entry.pci_function = address.function;
        return Ok(());
    }

    let Some(slot) = state.free_index() else {
        return Err(StorageError::NoSlot);
    };

    let mut entry = DeviceEntry::empty();
    entry.attached = true;
    entry.discovered = true;
    entry.removable = false;
    entry.name_len = name.len() as u8;
    entry.name[..name.len()].copy_from_slice(name);
    entry.kind = kind;
    entry.transport = DeviceTransport::Pci;
    entry.pci_bus = address.bus;
    entry.pci_device = address.device;
    entry.pci_function = address.function;
    state.devices[slot] = entry;
    state.push_event(StorageEventKind::Attached, name);
    Ok(())
}

pub fn probe_hardware() -> usize {
    STORAGE.with_mut(|state| {
        for entry in &mut state.devices {
            if entry.discovered && !entry.mounted {
                *entry = DeviceEntry::empty();
            }
        }

        let mut kind_counts = [0usize; 11];
        let mut discovered = 0usize;

        pci::enumerate_devices(|device| {
            let Some(kind) = classify_pci_device(device) else {
                return true;
            };

            let kind_index = kind as usize;
            let mut name = [0u8; MAX_DEVICE_NAME];
            let Some(name_len) = make_device_name(kind, kind_counts[kind_index], &mut name) else {
                return true;
            };

            if add_or_update_discovered_device(
                state,
                &name[..name_len],
                kind,
                pci::PciAddress {
                    bus: device.bus,
                    device: device.device,
                    function: device.function,
                },
            )
            .is_ok()
            {
                discovered += 1;
                kind_counts[kind_index] += 1;
            }

            true
        });

        discovered
    })
}

fn validate_name(name: &[u8]) -> Result<(), StorageError> {
    if name.is_empty() || name.len() > MAX_DEVICE_NAME {
        return Err(StorageError::InvalidName);
    }

    for b in name {
        let ok = b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_';
        if !ok {
            return Err(StorageError::InvalidName);
        }
    }
    Ok(())
}

fn build_mount_path<'a>(name: &'a [u8], out: &'a mut [u8; 32]) -> Result<&'a str, StorageError> {
    let total = MOUNT_PREFIX.len() + name.len();
    if total > out.len() {
        return Err(StorageError::InvalidName);
    }
    out[..MOUNT_PREFIX.len()].copy_from_slice(MOUNT_PREFIX);
    out[MOUNT_PREFIX.len()..total].copy_from_slice(name);
    core::str::from_utf8(&out[..total]).map_err(|_| StorageError::InvalidName)
}

fn build_meta_path<'a>(name: &'a [u8], out: &'a mut [u8; 48]) -> Result<&'a str, StorageError> {
    let mut mount = [0u8; 32];
    let mount_path = build_mount_path(name, &mut mount)?;
    let suffix = b"/DEVICE";
    let total = mount_path.len() + suffix.len();
    if total > out.len() {
        return Err(StorageError::InvalidName);
    }
    out[..mount_path.len()].copy_from_slice(mount_path.as_bytes());
    out[mount_path.len()..total].copy_from_slice(suffix);
    core::str::from_utf8(&out[..total]).map_err(|_| StorageError::InvalidName)
}

pub fn attach(name: &str, capacity_kb: u32, removable: bool) -> Result<(), StorageError> {
    let name_bytes = name.as_bytes();
    validate_name(name_bytes)?;
    if capacity_kb == 0 {
        return Err(StorageError::InvalidSize);
    }

    STORAGE.with_mut(|state| {
        if state.find_index(name_bytes).is_some() {
            return Err(StorageError::AlreadyExists);
        }
        let Some(slot) = state.free_index() else {
            return Err(StorageError::NoSlot);
        };

        let mut entry = DeviceEntry::empty();
        entry.attached = true;
        entry.mounted = false;
        entry.removable = removable;
        entry.capacity_kb = capacity_kb;
        entry.name_len = name_bytes.len() as u8;
        entry.name[..name_bytes.len()].copy_from_slice(name_bytes);
        entry.kind = DeviceKind::Simulated;
        entry.transport = DeviceTransport::Virtual;
        state.devices[slot] = entry;
        state.push_event(StorageEventKind::Attached, name_bytes);
        Ok(())
    })
}

pub fn detach(name: &str) -> Result<(), StorageError> {
    let name_bytes = name.as_bytes();
    validate_name(name_bytes)?;

    STORAGE.with_mut(|state| {
        let Some(index) = state.find_index(name_bytes) else {
            return Err(StorageError::NotFound);
        };

        if state.devices[index].discovered {
            return Err(StorageError::ManagedDevice);
        }

        if state.devices[index].mounted {
            return Err(StorageError::Busy);
        }

        state.push_event(StorageEventKind::Detached, name_bytes);
        state.devices[index] = DeviceEntry::empty();
        Ok(())
    })
}

pub fn mount(name: &str) -> Result<(), StorageError> {
    let name_bytes = name.as_bytes();
    validate_name(name_bytes)?;

    STORAGE.with_mut(|state| {
        let Some(index) = state.find_index(name_bytes) else {
            return Err(StorageError::NotFound);
        };
        let entry = &mut state.devices[index];
        if !entry.attached {
            return Err(StorageError::NotAttached);
        }
        if entry.mounted {
            return Err(StorageError::AlreadyMounted);
        }

        match fs::create_dir_path("/mnt") {
            Ok(_) | Err(fs::FsError::AlreadyExists) => {}
            Err(_) => return Err(StorageError::FsFailure),
        }

        let mut mount_buf = [0u8; 32];
        let mount_path = build_mount_path(name_bytes, &mut mount_buf)?;
        match fs::create_dir_path(mount_path) {
            Ok(_) | Err(fs::FsError::AlreadyExists) => {}
            Err(_) => return Err(StorageError::FsFailure),
        }

        let mut meta_buf = [0u8; 48];
        let meta_path = build_meta_path(name_bytes, &mut meta_buf)?;
        let mut meta = [0u8; 64];
        let mut offset = 0usize;
        let prefix = b"name=";
        meta[offset..offset + prefix.len()].copy_from_slice(prefix);
        offset += prefix.len();
        meta[offset..offset + name_bytes.len()].copy_from_slice(name_bytes);
        offset += name_bytes.len();
        meta[offset] = b'\n';
        offset += 1;

        let _ = fs::upsert_file_path(meta_path, &meta[..offset]);

        entry.mounted = true;
        state.push_event(StorageEventKind::Mounted, name_bytes);
        Ok(())
    })
}

pub fn unmount(name: &str) -> Result<(), StorageError> {
    let name_bytes = name.as_bytes();
    validate_name(name_bytes)?;

    STORAGE.with_mut(|state| {
        let Some(index) = state.find_index(name_bytes) else {
            return Err(StorageError::NotFound);
        };
        let entry = &mut state.devices[index];
        if !entry.mounted {
            return Err(StorageError::NotMounted);
        }

        let mut mount_buf = [0u8; 32];
        let mount_path = build_mount_path(name_bytes, &mut mount_buf)?;
        let mut meta_buf = [0u8; 48];
        let meta_path = build_meta_path(name_bytes, &mut meta_buf)?;

        let _ = fs::delete_path(meta_path);
        match fs::delete_path(mount_path) {
            Ok(()) | Err(fs::FsError::NotFound) => {}
            Err(fs::FsError::NotEmpty) => return Err(StorageError::Busy),
            Err(_) => return Err(StorageError::FsFailure),
        }

        entry.mounted = false;
        state.push_event(StorageEventKind::Unmounted, name_bytes);
        Ok(())
    })
}

pub fn list(out: &mut [DeviceSnapshot; MAX_STORAGE_DEVICES]) -> usize {
    STORAGE.with_ref(|state| {
        let mut count = 0usize;
        for entry in &state.devices {
            if !entry.attached {
                continue;
            }
            out[count] = DeviceSnapshot {
                name_len: entry.name_len,
                name: entry.name,
                attached: entry.attached,
                mounted: entry.mounted,
                removable: entry.removable,
                capacity_kb: entry.capacity_kb,
                kind: entry.kind,
                transport: entry.transport,
                pci_bus: entry.pci_bus,
                pci_device: entry.pci_device,
                pci_function: entry.pci_function,
            };
            count += 1;
        }
        count
    })
}

pub fn list_events(out: &mut [StorageEventSnapshot; MAX_STORAGE_EVENTS]) -> usize {
    STORAGE.with_ref(|state| {
        if state.event_count == 0 {
            return 0;
        }

        let start = if state.event_count < MAX_STORAGE_EVENTS {
            0
        } else {
            state.event_head
        };

        let mut count = 0usize;
        for i in 0..state.event_count {
            if count >= out.len() {
                break;
            }
            let index = (start + i) % MAX_STORAGE_EVENTS;
            out[count] = state.events[index];
            count += 1;
        }
        count
    })
}

pub fn clear_events() {
    STORAGE.with_mut(|state| {
        state.events = [StorageEventSnapshot::empty(); MAX_STORAGE_EVENTS];
        state.event_head = 0;
        state.event_count = 0;
    });
}
