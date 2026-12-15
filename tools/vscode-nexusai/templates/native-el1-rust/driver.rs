#![no_std]
#![no_main]

use core::panic::PanicInfo;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

const DRIVER_IRQ: u32 = {{ADDRESS}};
const NX_EL1_MODULE_ABI_VERSION: u32 = 1;

#[repr(C)]
pub struct KernelApi {
    pub abi_version: u32,
    pub reserved: u32,
    pub log: unsafe extern "C" fn(*const u8, usize),
    pub irq_enable: unsafe extern "C" fn(u32, u8) -> i32,
    pub irq_disable: unsafe extern "C" fn(u32) -> i32,
    pub mmio_read32: unsafe extern "C" fn(usize) -> u32,
    pub mmio_write32: unsafe extern "C" fn(usize, u32),
    pub monotonic_ticks: unsafe extern "C" fn() -> u64,
}

static KERNEL: AtomicPtr<KernelApi> = AtomicPtr::new(null_mut());
static INIT_SEEN: AtomicBool = AtomicBool::new(false);
static POLL_SEEN: AtomicBool = AtomicBool::new(false);
static IRQ_SEEN: AtomicBool = AtomicBool::new(false);

fn log(text: &[u8]) {
    let api = KERNEL.load(Ordering::Relaxed);
    if !api.is_null() {
        unsafe {
            ((*api).log)(text.as_ptr(), text.len());
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn nx_module_init(api: *const KernelApi) -> i32 {
    if api.is_null() || (*api).abi_version != NX_EL1_MODULE_ABI_VERSION {
        return -1;
    }
    KERNEL.store(api as *mut KernelApi, Ordering::Relaxed);
    INIT_SEEN.store(true, Ordering::Relaxed);
{{RUST_IRQ_INIT}}
    log(b"native: {{NAME}} initialized\n");
    0
}

#[no_mangle]
pub unsafe extern "C" fn nx_module_poll() {
{{POLL_BODY}}
}

#[no_mangle]
pub unsafe extern "C" fn nx_module_irq(irq_id: u32) {
{{RUST_IRQ_BODY}}
}

#[no_mangle]
pub unsafe extern "C" fn nx_module_deinit() {
{{RUST_IRQ_DEINIT}}
    log(b"native: {{NAME}} deinitialized\n");
    INIT_SEEN.store(false, Ordering::Relaxed);
    POLL_SEEN.store(false, Ordering::Relaxed);
    IRQ_SEEN.store(false, Ordering::Relaxed);
    KERNEL.store(null_mut(), Ordering::Relaxed);
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
