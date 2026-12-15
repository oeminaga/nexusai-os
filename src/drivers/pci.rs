// Minimal PCI device enumeration for QEMU virt machine
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicUsize, Ordering};
extern crate alloc;

// PCI ECAM (Enhanced Configuration Access Mechanism) base address for QEMU virt
// High ECAM at 0x4010000000 (QEMU 10.x virt machine default)
const PCI_ECAM_BASE: usize = 0x0040_1000_0000;

// MMIO allocator for PCI BARs (QEMU virt PCI MMIO window)
const PCI_MMIO_ALLOC_START: usize = 0x1000_0000; // Start of PCI MMIO window on virt
const PCI_MMIO_ALLOC_END: usize = 0x3EFF_0000; // End of 32-bit MMIO window (IO space starts here)

// Global MMIO allocator — shared across all PCI devices so each gets a unique range.
// Using a relaxed atomic is safe here because PCI init is sequential (single-core boot).
static NEXT_MMIO_ADDR: AtomicUsize = AtomicUsize::new(PCI_MMIO_ALLOC_START);

/// Returns true iff `[addr, addr + span)` lies entirely within the PCI MMIO
/// allocation window `[PCI_MMIO_ALLOC_START, PCI_MMIO_ALLOC_END)`.
///
/// A virtio device fully controls the capability `offset`/`length` (and the
/// notify multiplier) it advertises; this bound stops the driver from being
/// steered into issuing MMIO reads/writes at an attacker-chosen address —
/// notably kernel RAM, which begins at `0x4000_0000`, above the window end.
/// `checked_add` rejects spans that would wrap the address space.  Mirrored
/// by `pci_mmio_window_tests` in the host test crate — keep in sync.
fn mmio_addr_in_window(addr: usize, span: usize) -> bool {
    match addr.checked_add(span) {
        Some(end) => addr >= PCI_MMIO_ALLOC_START && end <= PCI_MMIO_ALLOC_END,
        None => false,
    }
}

// PCI configuration space offsets
const PCI_VENDOR_ID: usize = 0x00;
const PCI_DEVICE_ID: usize = 0x02;
const PCI_COMMAND: usize = 0x04;
const PCI_STATUS: usize = 0x06;
const PCI_CLASS_CODE: usize = 0x0B;
const PCI_SUBCLASS: usize = 0x0A;
const PCI_PROG_IF: usize = 0x09;
const PCI_HEADER_TYPE: usize = 0x0E;
const PCI_BAR0: usize = 0x10;
const PCI_CAP_PTR: usize = 0x34;

// PCI capability IDs
const PCI_CAP_ID_VNDR: u8 = 0x09; // Vendor-specific capability

// Virtio PCI capability types
const VIRTIO_PCI_CAP_COMMON_CFG: u8 = 1;
const VIRTIO_PCI_CAP_NOTIFY_CFG: u8 = 2;
const VIRTIO_PCI_CAP_ISR_CFG: u8 = 3;
const VIRTIO_PCI_CAP_DEVICE_CFG: u8 = 4;
const VIRTIO_PCI_CAP_PCI_CFG: u8 = 5;

// PCI command register bits
const PCI_COMMAND_IO: u16 = 0x0001;
const PCI_COMMAND_MEMORY: u16 = 0x0002;
const PCI_COMMAND_MASTER: u16 = 0x0004;

// Virtio PCI vendor/device IDs
const VIRTIO_PCI_VENDOR_ID: u16 = 0x1AF4;
const VIRTIO_GPU_DEVICE_ID: u16 = 0x1050; // virtio-gpu-pci modern device ID
const PCI_HEADER_TYPE_MULTIFUNCTION: u8 = 0x80;

// Public helper function for PCI config address calculation
pub fn calculate_config_address(bus: u8, device: u8, function: u8) -> usize {
    PCI_ECAM_BASE + ((bus as usize) << 20) + ((device as usize) << 15) + ((function as usize) << 12)
}

#[derive(Debug, Clone, Copy)]
pub struct PciAddress {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct PciDevice {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub class_code: u8,
    pub subclass: u8,
}

#[derive(Debug, Clone, Copy)]
pub struct VirtioPciCap {
    pub cap_type: u8,
    pub bar: u8,
    pub offset: u32,
    pub length: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct VirtioPciConfig {
    pub common_cfg: Option<VirtioPciCap>,
    pub notify_cfg: Option<VirtioPciCap>,
    pub notify_multiplier: u32,
    pub isr_cfg: Option<VirtioPciCap>,
    pub device_cfg: Option<VirtioPciCap>,
}

impl PciDevice {
    pub fn config_address(&self) -> usize {
        PCI_ECAM_BASE
            + ((self.bus as usize) << 20)
            + ((self.device as usize) << 15)
            + ((self.function as usize) << 12)
    }

    pub fn read_u8(&self, offset: usize) -> u8 {
        // Safety: `config_address()` yields a valid PCI ECAM MMIO address for this
        // device; `offset` is a PCI configuration space register offset within the
        // 4096-byte function window; volatile prevents the read from being optimized away.
        unsafe { read_volatile((self.config_address() + offset) as *const u8) }
    }

    pub fn read_u16(&self, offset: usize) -> u16 {
        let addr = self.config_address() + offset;
        // Safety: `addr` is a valid PCI ECAM MMIO address within the 4096-byte function
        // window; the address is naturally aligned for a u16 read; volatile prevents
        // the read from being optimized away.
        unsafe { read_volatile(addr as *const u16) }
    }

    pub fn read_u32(&self, offset: usize) -> u32 {
        // Safety: `config_address()` yields a valid PCI ECAM MMIO address for this
        // device; `offset` is a PCI configuration space register offset within the
        // 4096-byte function window; volatile prevents the read from being optimized away.
        unsafe { read_volatile((self.config_address() + offset) as *const u32) }
    }

    pub fn write_u32(&self, offset: usize, value: u32) {
        // Safety: `config_address()` yields a valid PCI ECAM MMIO address for this
        // device; `offset` is a PCI configuration space register offset within the
        // 4096-byte function window; single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            write_volatile((self.config_address() + offset) as *mut u32, value);
        }
    }

    /// Probe BAR size by writing all 1s and reading back
    pub fn probe_bar_size(&self, bar_index: u8) -> Option<usize> {
        if bar_index >= 6 {
            return None;
        }

        let bar_offset = PCI_BAR0 + (bar_index as usize * 4);

        // Save original value
        let original = self.read_u32(bar_offset);

        // Write all 1s
        self.write_u32(bar_offset, 0xFFFF_FFFF);

        // Read back to get size mask
        let size_mask = self.read_u32(bar_offset);

        // Restore original
        self.write_u32(bar_offset, original);

        if size_mask == 0 || size_mask == 0xFFFF_FFFF {
            return None;
        }

        // Memory BAR?
        if (size_mask & 0x1) != 0 {
            return None; // I/O BAR, skip
        }

        // Calculate size: invert bits and add 1
        let size = (!(size_mask & !0xF)) + 1;
        Some(size as usize)
    }

    /// Program BAR with the given address.
    /// Handles both 32-bit and 64-bit memory BARs.  For 64-bit BARs the high
    /// 32-bit register (BAR+4) is explicitly zeroed so the full 64-bit address
    /// is correctly formed for addresses below 4 GB.
    pub fn program_bar(&self, bar_index: u8, address: usize) {
        if bar_index >= 6 {
            return;
        }

        let bar_offset = PCI_BAR0 + (bar_index as usize * 4);

        // Read current BAR type bits (hardwired by hardware, survive across probes).
        let bar_type = self.read_u32(bar_offset);
        let is_64bit = (bar_type & 0x1 == 0) && ((bar_type & 0x6) == 0x4);

        // Write the low 32-bit address.
        self.write_u32(bar_offset, address as u32);

        // If 64-bit BAR, the adjacent high register must also be written so the
        // device sees a correct 64-bit address.  Our addresses are always < 4 GB
        // so the high half is always 0.
        if is_64bit && bar_index < 5 {
            self.write_u32(bar_offset + 4, (address >> 32) as u32);
        }
    }

    pub fn write_u16(&self, offset: usize, value: u16) {
        // Safety: `config_address()` yields a valid PCI ECAM MMIO address for this
        // device; `offset` is a PCI configuration space register offset within the
        // 4096-byte function window; the address is naturally aligned for a u16 write;
        // single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            write_volatile((self.config_address() + offset) as *mut u16, value);
        }
    }

    /// Byte-wide config write.  Some devices decode config registers by
    /// access size — QEMU's i6300esb honours its lock register (0x68) only
    /// for 1-byte writes (`hw/watchdog/wdt_i6300esb.c`).
    pub fn write_u8(&self, offset: usize, value: u8) {
        // Safety: see write_u16; single byte inside the 4096-byte window.
        unsafe {
            write_volatile((self.config_address() + offset) as *mut u8, value);
        }
    }

    pub fn enable_bus_master(&self) {
        let mut command = self.read_u16(PCI_COMMAND);
        command |= PCI_COMMAND_MEMORY | PCI_COMMAND_MASTER;
        self.write_u16(PCI_COMMAND, command);
    }

    pub fn get_bar0(&self) -> Option<usize> {
        let bar0 = self.read_u32(PCI_BAR0);
        if bar0 == 0 || bar0 == 0xFFFF_FFFF {
            return None;
        }

        // Check if it's a memory BAR (bit 0 clear)
        if (bar0 & 0x1) != 0 {
            return None; // I/O space BAR, not supported
        }

        // Extract base address (bits 4-31 for 32-bit BAR)
        Some((bar0 & !0xF) as usize)
    }

    pub fn find_virtio_capabilities(&self) -> Option<VirtioPciConfig> {
        // Check if device has capabilities list
        let status = self.read_u16(PCI_STATUS);
        if (status & 0x10) == 0 {
            return None; // No capabilities list
        }

        let mut cap_ptr = self.read_u8(PCI_CAP_PTR) as usize;
        let mut config = VirtioPciConfig {
            common_cfg: None,
            notify_cfg: None,
            notify_multiplier: 0,
            isr_cfg: None,
            device_cfg: None,
        };

        // Walk the capabilities list
        while cap_ptr != 0 && cap_ptr < 256 {
            let cap_id = self.read_u8(cap_ptr);

            if cap_id == PCI_CAP_ID_VNDR {
                // Vendor-specific capability - check if it's virtio
                let cap_len = self.read_u8(cap_ptr + 2);
                if cap_len >= 16 {
                    let cfg_type = self.read_u8(cap_ptr + 3);
                    let bar = self.read_u8(cap_ptr + 4);
                    let offset = self.read_u32(cap_ptr + 8);
                    let length = self.read_u32(cap_ptr + 12);

                    // The BAR index is device-controlled config space.  A PCI
                    // function has at most 6 BARs (0..=5); an out-of-range
                    // value would later index the fixed `[_; 6]`
                    // `bars_needed` / `bar_bases` arrays in `VirtioPciDevice`
                    // and panic (kernel abort under a malicious or buggy
                    // backend).  Ignore any capability with a bad BAR index —
                    // but DON'T `continue` (that would skip the cap-list
                    // advance below and loop forever).
                    if (bar as usize) < 6 {
                        let cap = VirtioPciCap {
                            cap_type: cfg_type,
                            bar,
                            offset,
                            length,
                        };

                        match cfg_type {
                            VIRTIO_PCI_CAP_COMMON_CFG => {
                                config.common_cfg = Some(cap);
                            }
                            VIRTIO_PCI_CAP_NOTIFY_CFG => {
                                config.notify_cfg = Some(cap);
                                // notify_off_multiplier is an extra u32 at cap_ptr+16
                                if cap_len >= 20 {
                                    config.notify_multiplier = self.read_u32(cap_ptr + 16);
                                }
                            }
                            VIRTIO_PCI_CAP_ISR_CFG => config.isr_cfg = Some(cap),
                            VIRTIO_PCI_CAP_DEVICE_CFG => config.device_cfg = Some(cap),
                            _ => {}
                        }
                    }
                }
            }

            // Next capability
            cap_ptr = self.read_u8(cap_ptr + 1) as usize;
        }

        if config.common_cfg.is_some() {
            Some(config)
        } else {
            None
        }
    }

    pub fn get_bar_address(&self, bar_index: u8) -> Option<usize> {
        if bar_index >= 6 {
            return None;
        }

        let bar_offset = PCI_BAR0 + (bar_index as usize * 4);
        let bar = self.read_u32(bar_offset);

        if bar == 0 || bar == 0xFFFF_FFFF {
            return None;
        }

        if (bar & 0x1) != 0 {
            return None; // I/O space BAR
        }

        Some((bar & !0xF) as usize)
    }
}

/// Allocate an MMIO window from the global PCI BAR allocator and program
/// BAR0 of `pci` to that address, then enable Memory + Bus Master in the
/// command register.  Returns the resolved BAR0 base address on success.
///
/// Used by domain drivers (e.g. NPU `PCIe` discovery) that match a device
/// by vendor/device ID after the generic `VirtIO` enumerator has run.  If
/// BAR0 is already programmed into the kernel's MMIO window (e.g. by a
/// previous probe), the existing address is returned without reprogramming.
pub fn alloc_and_program_bar0(pci: &PciDevice) -> Option<usize> {
    if let Some(existing) = pci.get_bar_address(0) {
        if (PCI_MMIO_ALLOC_START..PCI_MMIO_ALLOC_END).contains(&existing) {
            pci.enable_bus_master();
            return Some(existing);
        }
    }

    let size = pci.probe_bar_size(0)?;
    let mut next = NEXT_MMIO_ADDR.load(Ordering::Relaxed);
    // Align up to the BAR's natural size (PCI spec).
    next = (next + (size - 1)) & !(size - 1);
    if next.checked_add(size)? > PCI_MMIO_ALLOC_END {
        return None;
    }

    pci.program_bar(0, next);
    NEXT_MMIO_ADDR.store(next + size, Ordering::Relaxed);
    pci.enable_bus_master();
    Some(next)
}

pub fn enumerate_devices(mut visit: impl FnMut(PciDevice) -> bool) {
    // RK3588 has no QEMU-style flat ECAM at PCI_ECAM_BASE (0x4010_0000_0000);
    // that window is unmapped in the RK3588 identity map, so reading it would
    // fault during boot (storage::probe_hardware + discover_pcie_npus both run
    // here).  RK3588's DesignWare PCIe controllers live at SoC-specific bases
    // and need a dedicated driver — until then, enumerate nothing.  See
    // `vm.rs:bootstrap_identity_map` (rk3588 variant) for the mapped windows.
    #[cfg(feature = "soc-rk3588")]
    {
        let _ = &mut visit;
        return;
    }
    #[cfg(not(feature = "soc-rk3588"))]
    for device in 0..32u8 {
        let dev0 = PciDevice {
            bus: 0,
            device,
            function: 0,
            vendor_id: 0,
            device_id: 0,
            class_code: 0,
            subclass: 0,
        };

        let vendor_id = dev0.read_u16(PCI_VENDOR_ID);
        if vendor_id == 0xFFFF || vendor_id == 0x0000 {
            continue;
        }

        let header_type = dev0.read_u8(PCI_HEADER_TYPE);
        let function_count = if (header_type & PCI_HEADER_TYPE_MULTIFUNCTION) != 0 {
            8
        } else {
            1
        };

        for function in 0..function_count {
            let dev = PciDevice {
                bus: 0,
                device,
                function,
                vendor_id: 0,
                device_id: 0,
                class_code: 0,
                subclass: 0,
            };

            let vendor_id = dev.read_u16(PCI_VENDOR_ID);
            if vendor_id == 0xFFFF || vendor_id == 0x0000 {
                continue;
            }

            let enumerated = PciDevice {
                bus: 0,
                device,
                function,
                vendor_id,
                device_id: dev.read_u16(PCI_DEVICE_ID),
                class_code: dev.read_u8(PCI_CLASS_CODE),
                subclass: dev.read_u8(PCI_SUBCLASS),
            };

            if !visit(enumerated) {
                return;
            }
        }
    }
}

#[inline(never)]
pub fn scan_pci_bus() -> Option<PciDevice> {
    // No flat QEMU ECAM on RK3588 — see `enumerate_devices`.  The window is
    // unmapped, so probe nothing rather than fault.  (RK3588 boards use native
    // display drivers, not virtio-gpu, so this path normally isn't reached.)
    #[cfg(feature = "soc-rk3588")]
    {
        return None;
    }
    #[cfg(not(feature = "soc-rk3588"))]
    {
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);

        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("nexusai: GPU PCI scan started");

        // Scan bus 0, devices 0-31, function 0
        for device in 0..32 {
            let dev = PciDevice {
                bus: 0,
                device,
                function: 0,
                vendor_id: 0,
                device_id: 0,
                class_code: 0,
                subclass: 0,
            };

            let vendor_id = dev.read_u16(PCI_VENDOR_ID);
            if vendor_id == 0xFFFF || vendor_id == 0x0000 {
                continue; // No device present
            }

            let device_id = dev.read_u16(PCI_DEVICE_ID);

            // Debug: print any virtio devices found
            if vendor_id == VIRTIO_PCI_VENDOR_ID {
                uart.write_line(&alloc::format!(
                    "nexusai: GPU scan found virtio vendor at device {device}: 0x{device_id:04x}"
                ));
            }

            // Check if this is a virtio-gpu device (modern device ID 0x1050)
            if vendor_id == VIRTIO_PCI_VENDOR_ID && device_id == VIRTIO_GPU_DEVICE_ID {
                uart.write_line("nexusai: Found virtio-gpu on PCI bus");

                let class_code = dev.read_u8(PCI_CLASS_CODE);
                let subclass = dev.read_u8(PCI_SUBCLASS);

                return Some(PciDevice {
                    bus: 0,
                    device,
                    function: 0,
                    vendor_id,
                    device_id,
                    class_code,
                    subclass,
                });
            }
        }

        uart.write_line("nexusai: GPU PCI scan complete - no GPU found");
        None
    }
}

pub struct VirtioPciDevice {
    pci: PciDevice,
    config: VirtioPciConfig,
    bar_bases: [Option<usize>; 6],
}

impl VirtioPciDevice {
    pub fn new(pci: PciDevice) -> Option<Self> {
        Self::new_with_logging(pci, true)
    }

    pub fn new_silent(pci: PciDevice) -> Option<Self> {
        Self::new_with_logging(pci, false)
    }

    fn new_with_logging(pci: PciDevice, log_init: bool) -> Option<Self> {
        if log_init {
            let mut uart = crate::drivers::uart::Uart::new();
            uart.write_line(&alloc::format!(
                "nexusai: Initializing PCI virtio device dev={} id=0x{:04x}...",
                pci.device,
                pci.device_id
            ));
        }

        // Find virtio capabilities first to know which BARs we need
        let config = pci.find_virtio_capabilities()?;

        // Determine which BARs are used by capabilities
        let mut bars_needed = [false; 6];
        if let Some(cap) = config.common_cfg {
            bars_needed[cap.bar as usize] = true;
        }
        if let Some(cap) = config.notify_cfg {
            bars_needed[cap.bar as usize] = true;
        }
        if let Some(cap) = config.isr_cfg {
            bars_needed[cap.bar as usize] = true;
        }
        if let Some(cap) = config.device_cfg {
            bars_needed[cap.bar as usize] = true;
        }

        // Program BARs using the global allocator so all PCI devices
        // get non-overlapping MMIO ranges.
        let mut bar_bases = [None; 6];
        let mut next_mmio_addr = NEXT_MMIO_ADDR.load(Ordering::Relaxed);

        for i in 0..6u8 {
            if !bars_needed[i as usize] {
                continue;
            }

            // Reuse an already-programmed BAR when possible. This avoids
            // consuming additional MMIO window space on repeated init/probe
            // of the same device.
            if let Some(existing) = pci.get_bar_address(i) {
                if (PCI_MMIO_ALLOC_START..PCI_MMIO_ALLOC_END).contains(&existing) {
                    bar_bases[i as usize] = Some(existing);
                    continue;
                }
            }

            // Probe size
            if let Some(size) = pci.probe_bar_size(i) {
                // Align address to size
                next_mmio_addr = (next_mmio_addr + (size - 1)) & !(size - 1);

                if next_mmio_addr + size > PCI_MMIO_ALLOC_END {
                    let mut uart = crate::drivers::uart::Uart::new();
                    uart.write_line("nexusai: ERROR - Out of MMIO space for BARs");
                    return None;
                }

                // Program the BAR
                pci.program_bar(i, next_mmio_addr);
                bar_bases[i as usize] = Some(next_mmio_addr);

                next_mmio_addr += size;
            }
        }

        // Commit the advanced allocator pointer so the next device starts after us.
        NEXT_MMIO_ADDR.store(next_mmio_addr, Ordering::Relaxed);

        // Now enable the PCI device
        let mut command = pci.read_u16(PCI_COMMAND);
        command |= PCI_COMMAND_MEMORY | PCI_COMMAND_MASTER;
        pci.write_u16(PCI_COMMAND, command);

        // Give device time to initialize after PCI enable
        for _ in 0..10000 {
            core::hint::spin_loop();
        }

        // Create device instance
        let device = Self {
            pci,
            config,
            bar_bases,
        };

        // Reset virtio device before first use (required by virtio 1.0 spec)
        device.write_common_u8(VIRTIO_PCI_COMMON_STATUS, 0);

        // Wait for device reset to complete
        for _ in 0..1000 {
            core::hint::spin_loop();
        }

        Some(device)
    }

    fn get_mapped_address(&self, cap: &VirtioPciCap) -> Option<usize> {
        let bar_base = self.bar_bases[cap.bar as usize]?;
        let result = bar_base.checked_add(cap.offset as usize)?;
        // SECURITY: `cap.offset` and `cap.length` are read verbatim from
        // device-controlled PCI capability config space.  A malicious or
        // emulated virtio device can advertise an `offset` that places
        // `bar_base + offset` outside its BAR — e.g. into kernel RAM at
        // 0x4000_0000+, which sits above PCI_MMIO_ALLOC_END — and every
        // `read_/write_common_*` would then issue a `read_volatile`/
        // `write_volatile` at that attacker-chosen address (a device→kernel
        // memory R/W primitive).  Require the whole declared capability window
        // `[result, result+length)` to lie inside the PCI MMIO allocation
        // window; fail closed otherwise.
        if !mmio_addr_in_window(result, cap.length as usize) {
            return None;
        }
        Some(result)
    }

    pub fn read_common_u8(&self, offset: usize) -> Option<u8> {
        let cap = self.config.common_cfg?;
        let addr = self.get_mapped_address(&cap)? + offset;
        // Safety: `addr` is derived from a BAR-mapped MMIO region programmed during init;
        // the offset is within the virtio common configuration structure; volatile prevents
        // the read from being optimized away.
        Some(unsafe { core::ptr::read_volatile(addr as *const u8) })
    }

    pub fn read_common_u16(&self, offset: usize) -> Option<u16> {
        let cap = self.config.common_cfg?;
        let addr = self.get_mapped_address(&cap)? + offset;
        // Safety: `addr` is derived from a BAR-mapped MMIO region programmed during init;
        // the offset is within the virtio common configuration structure; volatile prevents
        // the read from being optimized away.
        Some(unsafe { core::ptr::read_volatile(addr as *const u16) })
    }

    pub fn read_common_u32(&self, offset: usize) -> Option<u32> {
        let cap = self.config.common_cfg?;
        // Route through the bounds-checked `get_mapped_address` (which clamps
        // the device-controlled `cap.offset` to the PCI MMIO window) rather
        // than recomputing the address unchecked.
        let addr = self.get_mapped_address(&cap)? + offset;

        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        // Safety: `addr` is derived from a BAR-mapped MMIO region programmed during init;
        // the offset is within the virtio common configuration structure; volatile prevents
        // the read from being optimized away.
        let value = unsafe { core::ptr::read_volatile(addr as *const u32) };
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);

        Some(value)
    }

    pub fn write_common_u8(&self, offset: usize, value: u8) -> Option<()> {
        let cap = self.config.common_cfg?;
        let addr = self.get_mapped_address(&cap)? + offset;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        // Safety: `addr` is derived from a BAR-mapped MMIO region programmed during init;
        // the offset is within the virtio common configuration structure;
        // single-threaded cooperative kernel prevents concurrent access.
        unsafe { core::ptr::write_volatile(addr as *mut u8, value) };
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        Some(())
    }

    pub fn write_common_u16(&self, offset: usize, value: u16) -> Option<()> {
        let cap = self.config.common_cfg?;
        let addr = self.get_mapped_address(&cap)? + offset;
        // Safety: `addr` is derived from a BAR-mapped MMIO region programmed during init;
        // the offset is within the virtio common configuration structure;
        // single-threaded cooperative kernel prevents concurrent access.
        unsafe { core::ptr::write_volatile(addr as *mut u16, value) };
        Some(())
    }

    pub fn write_common_u32(&self, offset: usize, value: u32) -> Option<()> {
        let cap = self.config.common_cfg?;
        let addr = self.get_mapped_address(&cap)? + offset;
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        // Safety: `addr` is derived from a BAR-mapped MMIO region programmed during init;
        // the offset is within the virtio common configuration structure;
        // single-threaded cooperative kernel prevents concurrent access.
        unsafe { core::ptr::write_volatile(addr as *mut u32, value) };
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        Some(())
    }

    pub fn write_common_u64(&self, offset: usize, value: u64) -> Option<()> {
        let cap = self.config.common_cfg?;
        let addr = self.get_mapped_address(&cap)? + offset;
        // Safety: `addr` is derived from a BAR-mapped MMIO region programmed during init;
        // the offset is within the virtio common configuration structure;
        // single-threaded cooperative kernel prevents concurrent access.
        unsafe { core::ptr::write_volatile(addr as *mut u64, value) };
        Some(())
    }

    pub fn read_common_u64(&self, offset: usize) -> Option<u64> {
        let cap = self.config.common_cfg?;
        let addr = self.get_mapped_address(&cap)? + offset;
        // Safety: `addr` is derived from a BAR-mapped MMIO region programmed during init;
        // the offset is within the virtio common configuration structure; volatile prevents
        // the read from being optimized away.
        Some(unsafe { core::ptr::read_volatile(addr as *const u64) })
    }

    pub fn enable_device(&self) {
        self.pci.enable_bus_master();
    }

    pub fn get_common_cfg_base(&self) -> Option<usize> {
        let cap = self.config.common_cfg?;
        self.get_mapped_address(&cap)
    }

    pub fn get_notify_base(&self) -> Option<usize> {
        let cap = self.config.notify_cfg?;
        self.get_mapped_address(&cap)
    }

    pub fn get_isr_base(&self) -> Option<usize> {
        let cap = self.config.isr_cfg?;
        self.get_mapped_address(&cap)
    }

    /// Compute the correct notify address for a queue's common-cfg notify offset.
    /// `notify_addr` = `notify_base` + `queue_notify_off` * `notify_multiplier`.
    /// When `notify_multiplier` == 0 all queues share the same address.
    pub fn get_notify_addr(&self, queue_notify_off: u16) -> Option<usize> {
        let cap = self.config.notify_cfg?;
        let base = self.get_mapped_address(&cap)?;
        let mult = self.config.notify_multiplier as usize;
        // `notify_multiplier` is device-controlled; `off * mult` can be large.
        // Overflow-check the arithmetic and bound the final notify address
        // (a u16 write → span 2) to the PCI MMIO window so the device cannot
        // redirect the queue-notify write into kernel memory.
        let addr = if mult == 0 {
            base
        } else {
            base.checked_add((queue_notify_off as usize).checked_mul(mult)?)?
        };
        if !mmio_addr_in_window(addr, 2) {
            return None;
        }
        Some(addr)
    }

    /// Base address of the device-specific configuration region (e.g. MAC for NET).
    pub fn get_device_cfg_base(&self) -> Option<usize> {
        let cap = self.config.device_cfg?;
        self.get_mapped_address(&cap)
    }
}

// Virtio 1.0 PCI common configuration register offsets
pub const VIRTIO_PCI_COMMON_DFSELECT: usize = 0;
pub const VIRTIO_PCI_COMMON_DF: usize = 4;
pub const VIRTIO_PCI_COMMON_GFSELECT: usize = 8;
pub const VIRTIO_PCI_COMMON_GF: usize = 12;
pub const VIRTIO_PCI_COMMON_MSIX: usize = 16;
pub const VIRTIO_PCI_COMMON_NUMQ: usize = 18;
pub const VIRTIO_PCI_COMMON_STATUS: usize = 20;
pub const VIRTIO_PCI_COMMON_CFGGENERATION: usize = 21;
pub const VIRTIO_PCI_COMMON_Q_SELECT: usize = 22;
pub const VIRTIO_PCI_COMMON_Q_SIZE: usize = 24;
pub const VIRTIO_PCI_COMMON_Q_MSIX: usize = 26;
pub const VIRTIO_PCI_COMMON_Q_ENABLE: usize = 28;
pub const VIRTIO_MSI_NO_VECTOR: u16 = 0xFFFF;
pub const VIRTIO_PCI_COMMON_Q_NOFF: usize = 30;
pub const VIRTIO_PCI_COMMON_Q_DESCLO: usize = 32;
pub const VIRTIO_PCI_COMMON_Q_DESCHI: usize = 36;
pub const VIRTIO_PCI_COMMON_Q_AVAILLO: usize = 40;
pub const VIRTIO_PCI_COMMON_Q_AVAILHI: usize = 44;
pub const VIRTIO_PCI_COMMON_Q_USEDLO: usize = 48;
pub const VIRTIO_PCI_COMMON_Q_USEDHI: usize = 52;
