//! Production ELF process launch and last-process return to the EL1 caller.

use super::frame_allocator::PAGE_FRAMES;
use super::memory::PAGE_SIZE_4K;
use super::process::{self, Pid, ProcessState, SavedRegisters};
use super::vm::UserMapFlags;
use core::sync::atomic::{AtomicU16, Ordering};

const USER_STACK_VA: usize = 0x1_0080_0000;
const USER_STACK_PAGES: usize = 16;
const USER_STACK_SIZE: usize = USER_STACK_PAGES * PAGE_SIZE_4K;
const USER_STACK_TOP: u64 = (USER_STACK_VA + USER_STACK_SIZE) as u64;
const IDLE_CODE_VA: usize = 0x1_0000_0000;
const IDLE_STACK_VA: usize = 0x1_0001_0000;
const IDLE_CODE: [u32; 2] = [0xd320_0003, 0x1400_0000];
static IDLE_PID: AtomicU16 = AtomicU16::new(process::PID_KERNEL);

#[repr(C)]
pub struct KernelReturnContext {
    slots: [u64; 15],
}

impl KernelReturnContext {
    const fn zeroed() -> Self {
        Self { slots: [0; 15] }
    }
}

static mut RETURN_CONTEXT: *mut KernelReturnContext = core::ptr::null_mut();

unsafe extern "C" {
    fn process_enter_el0(frame: *const SavedRegisters, context: *mut KernelReturnContext);
    fn process_return_to_kernel(context: *mut KernelReturnContext) -> !;
}

pub fn return_is_armed() -> bool {
    !unsafe { core::ptr::read_volatile(core::ptr::addr_of!(RETURN_CONTEXT)) }.is_null()
}

pub fn return_to_kernel() -> ! {
    process::set_current_pid(process::PID_KERNEL);
    process::switch_address_space(super::vm::kernel_ttbr0());
    let context = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(RETURN_CONTEXT)) };
    if context.is_null() {
        panic!("EL0 process exit without a kernel return context");
    }
    unsafe { process_return_to_kernel(context) }
}

pub fn exited(pid: Pid) -> bool {
    process::with_process(pid, |process| process.state == ProcessState::Zombie).unwrap_or(false)
}

fn enter_with_return(frame: &SavedRegisters) {
    let mut context = KernelReturnContext::zeroed();
    unsafe {
        core::ptr::write_volatile(core::ptr::addr_of_mut!(RETURN_CONTEXT), &mut context);
        process_enter_el0(frame, &mut context);
        core::ptr::write_volatile(
            core::ptr::addr_of_mut!(RETURN_CONTEXT),
            core::ptr::null_mut(),
        );
    }
    process::reap_zombies();
}

pub fn is_idle(pid: Pid) -> bool {
    pid != process::PID_KERNEL && pid == IDLE_PID.load(Ordering::Acquire)
}

pub fn applications_active() -> usize {
    let mut count = 0;
    for slot in 0..process::MAX_PROCESSES {
        if let Some(process) = process::get_process_by_slot(slot) {
            if !is_idle(process.pid)
                && matches!(
                    process.state,
                    ProcessState::Ready | ProcessState::Running | ProcessState::Blocked
                )
            {
                count += 1;
            }
        }
    }
    count
}

fn ensure_idle() -> Result<(), &'static str> {
    let existing = IDLE_PID.load(Ordering::Acquire);
    if existing != process::PID_KERNEL && process::process_exists(existing) {
        return Ok(());
    }
    let pt = super::vm::ProcessPageTable::new().ok_or("could not create the idle address space")?;
    let code_pa = PAGE_FRAMES
        .alloc_frame()
        .ok_or("could not allocate idle code")?;
    let stack_pa = PAGE_FRAMES
        .alloc_frame()
        .ok_or("could not allocate the idle stack")?;
    unsafe {
        core::ptr::write_bytes(code_pa as *mut u8, 0, PAGE_SIZE_4K);
        core::ptr::copy_nonoverlapping(IDLE_CODE.as_ptr().cast::<u8>(), code_pa as *mut u8, 8);
        core::ptr::write_bytes(stack_pa as *mut u8, 0, PAGE_SIZE_4K);
    }
    pt.map_user_page_4k(
        IDLE_CODE_VA,
        code_pa,
        UserMapFlags {
            writable: false,
            executable: true,
        },
    )
    .map_err(|_| "could not map idle code")?;
    pt.map_user_page_4k(
        IDLE_STACK_VA,
        stack_pa,
        UserMapFlags {
            writable: true,
            executable: false,
        },
    )
    .map_err(|_| "could not map the idle stack")?;
    let pid = process::spawn(
        IDLE_CODE_VA as u64,
        pt.ttbr0(),
        (IDLE_STACK_VA + PAGE_SIZE_4K) as u64,
        0,
    )
    .ok_or("could not spawn the idle task")?;
    super::rtos_service::set_priority(pid, 0).map_err(|_| "could not prioritize the idle task")?;
    core::mem::forget(pt);
    IDLE_PID.store(pid, Ordering::Release);
    Ok(())
}

pub fn execute(image: &[u8]) -> Result<(Pid, i64), &'static str> {
    execute_with_args(image, &[])
}

pub fn execute_with_args(image: &[u8], args: &[&str]) -> Result<(Pid, i64), &'static str> {
    if args.len() > 16 {
        return Err("too many process arguments");
    }
    ensure_idle()?;
    let loaded = super::elf::load_elf(image).map_err(|_| "invalid or unsupported AArch64 ELF")?;
    let stack_pa = PAGE_FRAMES
        .alloc_frames(USER_STACK_PAGES)
        .ok_or("not enough memory for the user stack")?;
    for page in 0..USER_STACK_PAGES {
        unsafe {
            core::ptr::write_bytes((stack_pa + page * PAGE_SIZE_4K) as *mut u8, 0, PAGE_SIZE_4K);
        }
        loaded
            .page_table
            .map_user_page_4k(
                USER_STACK_VA + page * PAGE_SIZE_4K,
                stack_pa + page * PAGE_SIZE_4K,
                UserMapFlags {
                    writable: true,
                    executable: false,
                },
            )
            .map_err(|_| "could not map the user stack")?;
    }

    let argv_bytes = (args.len() + 1) * core::mem::size_of::<u64>();
    let argv_va = (USER_STACK_TOP as usize - argv_bytes) & !0xF;
    let mut cursor = USER_STACK_VA;
    let mut argv = [0u64; 17];
    for (index, arg) in args.iter().enumerate() {
        let bytes = arg.as_bytes();
        if cursor + bytes.len() + 1 > argv_va {
            return Err("process arguments exceed the user stack");
        }
        argv[index] = cursor as u64;
        unsafe {
            let destination = (stack_pa + cursor - USER_STACK_VA) as *mut u8;
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), destination, bytes.len());
            destination.add(bytes.len()).write(0);
        }
        cursor += bytes.len() + 1;
    }
    for (index, pointer) in argv.iter().enumerate().take(args.len() + 1) {
        unsafe {
            ((stack_pa + argv_va - USER_STACK_VA) as *mut u64)
                .add(index)
                .write(*pointer);
        }
    }

    let pid = process::spawn(loaded.entry, loaded.ttbr0, argv_va as u64, 1024 * 1024)
        .ok_or("process table is full")?;
    process::with_process_mut(pid, |process| {
        process.user_stack_base = USER_STACK_VA as u64;
        process.user_stack_size = USER_STACK_SIZE;
        process.regs.x[0] = args.len() as u64;
        process.regs.x[1] = argv_va as u64;
        process.regs.x[2] = 0;
    });
    core::mem::forget(loaded.page_table);

    let ttbr0 = process::schedule_next().ok_or("no ready process")?;
    let selected = process::current_pid();
    let regs = process::get_process(selected)
        .ok_or("selected process disappeared")?
        .regs;
    process::switch_address_space(ttbr0);
    enter_with_return(&regs);
    let status = super::rtos_service::take_exit_status(pid).unwrap_or(0);
    Ok((pid, status))
}

#[cfg(feature = "driver-modules")]
pub fn execute_driver_with_args(
    image: &[u8],
    args: &[&str],
    script_id: u32,
) -> Result<(Pid, i64), &'static str> {
    super::sandbox::capability::verify_source_hash(script_id, image)?;
    super::sandbox::capability::set_current_script(script_id);
    let result = execute_with_args(image, args);
    super::sandbox::capability::clear_current_script();
    result
}
