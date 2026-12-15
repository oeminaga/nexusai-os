/* RK3588 linker script
 *
 * DRAM starts at 0x0020_0000 on the RK3588, but ATF / OP-TEE occupy the
 * first few megabytes.  U-Boot typically loads the kernel at 0x0048_0000.
 * We use that address as our entry point so the same binary works when
 * chainloaded from U-Boot SPL → ATF → kernel or written directly to eMMC
 * boot partition with the matching header offset.
 *
 * Heap is 16 MiB — the frame allocator and dynamic heap extend into the
 * remaining DRAM at runtime (probed via FDT /memory@... node).
 */

ENTRY(_start)

SECTIONS
{
  . = 0x00480000;

  .text : {
    __text_start = .;
    KEEP(*(.text._start))
    *(.text*)
    __text_end = .;
  }

  .rodata : {
    __rodata_start = .;
    *(.rodata*)
    __rodata_end = .;
  }

  /* Page tables live LOW in the image (their own 2 MiB granule, far below
   * .bss/.boot_stack) so a stack overflow or forward .bss overrun can never
   * reach them regardless of .bss size — this is the fix for the base-anchored
   * zero-write that was corrupting L2_LOW_DEVICE when it sat just under the
   * boot stack. PROGBITS (not NOLOAD) so the loader zero-initialises them,
   * preserving each table's [0;512] const-init and DYNAMIC_L2_TABLES.used=false. */
  . = ALIGN(4096);
  __page_tables_start = .;
  .page_tables : { KEEP(*(.page_tables)) }
  . = ALIGN(4096);
  __page_tables_end = .;

  .data : {
    __data_start = .;
    *(.data*)
    __data_end = .;
  }

  .bss : {
    __bss_start = .;
    *(.bss*)
    *(COMMON)
    __bss_end = .;
  }

  . = ALIGN(4096);
  __noinit_start = .;
  .noinit (NOLOAD) : { KEEP(*(.noinit*)) }
  . = __noinit_start + 0x2000;   /* 8 KiB, unconditional */
  __noinit_end = .;
  ASSERT(__noinit_end - __noinit_start <= 0x2000,
         ".noinit exceeds reserved 8 KiB - increase reservation or shrink ring")

  /*
   * Stack guard page: a 4 KiB region between BSS and the boot stack so a deep
   * stack overflow (deepest secondary core's SP growing past
   * `__boot_stack_start`) lands in the guard rather than silently clobbering
   * BSS.  Reserved NOLOAD; `vm::install_stack_guard()` remaps it as an
   * access-fault region so any read/write triggers a diagnosable abort.
   * Referenced by vm::bootstrap_identity_map + kmain — must exist on every board.
   */
  . = ALIGN(4096);
  __stack_guard_start = .;
  . = . + 0x1000;
  __stack_guard_end = .;

  . = ALIGN(4096);
  .boot_stack (NOLOAD) : {
    *(.boot_stack)
  }

  . = ALIGN(16);
  __heap_start = .;
  . = . + 0x01000000;  /* 16 MiB initial heap */
  __heap_end = .;
}
