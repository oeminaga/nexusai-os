#![no_std]
#![no_main]

use core::panic::PanicInfo;

const EPERM: i64 = -1;

#[cfg(out_of_scope)]
const PROBE_BUS: &[u8] = b"i2c1";
#[cfg(not(out_of_scope))]
const PROBE_BUS: &[u8] = b"virtual0";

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
    let path = b"/etc/agentic";
    let mut fs_buffer = 0u8;
    let fs_result = unsafe {
        svc6(
            12,
            path.as_ptr() as u64,
            path.len() as u64,
            &mut fs_buffer as *mut u8 as u64,
            1,
            0,
            0,
        )
    };
    if fs_result != EPERM {
        write(b"nxdrv: ERROR fs scope bypass\n");
        return 2;
    }
    write(b"nxdrv: fs scope PASS\n");

    let mut write_byte = 0u8;
    let mut read_byte = 0xffu8;
    let request = I2cRequest {
        bus_ptr: PROBE_BUS.as_ptr() as u64,
        bus_len: PROBE_BUS.len() as u64,
        address: 0x48,
        reserved: 0,
        write_ptr: &mut write_byte as *mut u8 as u64,
        write_len: 1,
        read_ptr: &mut read_byte as *mut u8 as u64,
        read_len: 1,
    };
    let result = unsafe { svc6(417, &request as *const I2cRequest as u64, 0, 0, 0, 0, 0) };

    #[cfg(out_of_scope)]
    {
        if result < 0 {
            write(b"nxdrv: probe refused as expected\n");
            return 0;
        }
        write(b"nxdrv: ERROR out-of-scope transfer was allowed\n");
        2
    }

    #[cfg(not(out_of_scope))]
    {
        if result == 1 && read_byte == 0 {
            write(b"nxdrv: virtual probe PASS\n");
            return 0;
        }
        write(b"nxdrv: probe I/O error\n");
        2
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
