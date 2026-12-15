//! QEMU-only two-worker EL0 pre-emption fixture; never included in board images.

#[cfg(feature = "soc-rk3588")]
compile_error!("rtos-el0-test is a QEMU-only fixture and must never reach a board image");

use super::frame_allocator::PAGE_FRAMES;
use super::memory::PAGE_SIZE_4K;
use super::process::{self, Pid, SavedRegisters};
use super::vm::{ProcessPageTable, UserMapFlags};

const CODE_VA: usize = 0x1_0000_0000;
const STACK_VA: usize = 0x1_0001_0000;
const STACK_TOP: u64 = (STACK_VA + PAGE_SIZE_4K) as u64;

unsafe extern "C" {
    static rtos_el0_worker_a_start: u8;
    static rtos_el0_worker_a_end: u8;
    static rtos_el0_worker_b_start: u8;
    static rtos_el0_worker_b_end: u8;
    static rtos_el0_idle_start: u8;
    static rtos_el0_idle_end: u8;
    fn rtos_el0_test_enter(frame: *const SavedRegisters) -> !;
}

fn spawn_worker(start: &u8, end: &u8, priority: u8) -> Option<(Pid, ProcessPageTable)> {
    let code_len = (end as *const u8 as usize).checked_sub(start as *const u8 as usize)?;
    if code_len == 0 || code_len > PAGE_SIZE_4K {
        return None;
    }
    let pt = ProcessPageTable::new()?;
    let code_pa = PAGE_FRAMES.alloc_frame()?;
    let stack_pa = PAGE_FRAMES.alloc_frame()?;
    unsafe {
        core::ptr::write_bytes(code_pa as *mut u8, 0, PAGE_SIZE_4K);
        core::ptr::copy_nonoverlapping(start as *const u8, code_pa as *mut u8, code_len);
        core::ptr::write_bytes(stack_pa as *mut u8, 0, PAGE_SIZE_4K);
    }
    pt.map_user_page_4k(
        CODE_VA,
        code_pa,
        UserMapFlags {
            writable: false,
            executable: true,
        },
    )
    .ok()?;
    pt.map_user_page_4k(
        STACK_VA,
        stack_pa,
        UserMapFlags {
            writable: true,
            executable: false,
        },
    )
    .ok()?;
    let pid = process::spawn(CODE_VA as u64, pt.ttbr0(), STACK_TOP, 0)?;
    super::rtos_service::set_priority(pid, priority).ok()?;
    Some((pid, pt))
}

pub fn run() -> Result<(), &'static str> {
    let (worker_a, pt_a) = spawn_worker(
        unsafe { &rtos_el0_worker_a_start },
        unsafe { &rtos_el0_worker_a_end },
        1,
    )
    .ok_or("rtos el0test: could not create worker A")?;
    let (worker_b, pt_b) = spawn_worker(
        unsafe { &rtos_el0_worker_b_start },
        unsafe { &rtos_el0_worker_b_end },
        1,
    )
    .ok_or("rtos el0test: could not create worker B")?;
    let (_, pt_idle) = spawn_worker(
        unsafe { &rtos_el0_idle_start },
        unsafe { &rtos_el0_idle_end },
        0,
    )
    .ok_or("rtos el0test: could not create idle task")?;
    process::with_process_mut(worker_a, |process| {
        process.regs.x[19] = u64::from(worker_b);
    });
    core::mem::forget((pt_a, pt_b, pt_idle));

    let ttbr0 = process::schedule_next().ok_or("rtos el0test: no ready process")?;
    let pid = process::current_pid();
    let regs = process::get_process(pid)
        .ok_or("rtos el0test: selected process missing")?
        .regs;
    process::switch_address_space(ttbr0);
    unsafe { rtos_el0_test_enter(&regs) }
}
