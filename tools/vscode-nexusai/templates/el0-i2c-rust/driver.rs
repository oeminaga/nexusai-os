#![no_std]
#![no_main]

use core::panic::PanicInfo;

const WHO_AM_I_REGISTER: u8 = 0x00;
const EXPECTED_ID: u8 = 0x00;
const DRIVER_BUS: &[u8] = b"{{BUS}}";

#[repr(C)]
struct I2cRequest {
    bus_ptr: u64,
    bus_len: u64,
    address: u32,
    reserved: u32,
    write_ptr: u64,
    write_len: u64,
    read_ptr: u64,
    read_len: u64,
}

#[inline(always)]
unsafe fn svc6(number: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> i64 {
    let mut x0 = a0;
    core::arch::asm!(
        "svc #0",
        inout("x0") x0,
        in("x1") a1,
        in("x2") a2,
        in("x3") a3,
        in("x4") a4,
        in("x5") a5,
        in("x8") number,
        options(nostack, preserves_flags)
    );
    x0 as i64
}

fn write(text: &[u8]) {
    unsafe {
        svc6(1, 1, text.as_ptr() as u64, text.len() as u64, 0, 0, 0);
    }
}

#[no_mangle]
pub extern "C" fn main() -> i32 {
    let mut register = WHO_AM_I_REGISTER;
    let mut id = 0xffu8;
    let request = I2cRequest {
        bus_ptr: DRIVER_BUS.as_ptr() as u64,
        bus_len: DRIVER_BUS.len() as u64,
        address: {{ADDRESS}},
        reserved: 0,
        write_ptr: &mut register as *mut u8 as u64,
        write_len: 1,
        read_ptr: &mut id as *mut u8 as u64,
        read_len: 1,
    };
    let result = unsafe { svc6(417, &request as *const I2cRequest as u64, 0, 0, 0, 0, 0) };
    if result == 1 && id == EXPECTED_ID {
        write(b"nxdrv: {{NAME}} device ID matched\n");
        0
    } else {
        write(b"nxdrv: {{NAME}} unexpected device ID or I/O error\n");
        2
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
