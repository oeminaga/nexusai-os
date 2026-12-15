ENTRY(_start)

/*
 * FAULT (2026-09-29): explicit program headers so `.noinit` (the persisted
 * reset record + fault ring) sits in NO PT_LOAD segment.  QEMU's `-kernel`
 * ELF loader registers each PT_LOAD as a ROM blob and, on every guest reset,
 * re-copies filesz and ZERO-FILLS the memsz tail (qemu hw/core/loader.c
 * rom_reset).  With implicit headers lld folded .noinit into the data
 * segment's memsz, so a warm reset wiped the record and `last reset` always
 * read cold-power-on.  Boards boot the objcopy raw binary (NOBITS never in
 * the file) and linker_rk3588.ld is unaffected.
 */
PHDRS
{
  text   PT_LOAD FLAGS(5);   /* R X */
  rodata PT_LOAD FLAGS(4);   /* R   */
  data   PT_LOAD FLAGS(6);   /* R W */
}

SECTIONS
{
  . = 0x40080000;

  .text : {
    __text_start = .;
    KEEP(*(.text._start))
    *(.text*)
    __text_end = .;
  } :text

  /*
   * 2 MiB-align .rodata so it lands in its own block descriptor(s) in the
   * runtime page table.  The kernel maps RAM at 2 MiB granularity and
   * coalesces the (text, rodata) attribute set when a single block straddles
   * the boundary — without this alignment, the last block of .text shares
   * with the head of .rodata and the whole block is forced executable
   * (see is_text && is_rodata branch in src/kernel/vm.rs).  Forcing rodata
   * into its own block(s) lets it map as RO+UXN+PXN, so any corrupted
   * indirect call into a rodata address traps cleanly as an instruction-
   * fetch abort (EC=0x21) with ELR pointing at the bad target and X30
   * still holding the legitimate caller in .text.
   */
  . = ALIGN(0x200000);
  .rodata : {
    __rodata_start = .;
    *(.rodata*)
    __rodata_end = .;
  } :rodata

  .data : {
    __data_start = .;
    *(.data*)
    __data_end = .;
  } :data

  .bss : {
    __bss_start = .;
    *(.bss*)
    *(COMMON)
    __bss_end = .;
  }

  . = ALIGN(4096);
  __noinit_start = .;
  /* :NONE — see PHDRS above; .boot_stack below inherits it (a stack needs
   * no load image and no zeroing). */
  .noinit (NOLOAD) : { KEEP(*(.noinit*)) } :NONE
  . = __noinit_start + 0x2000;   /* 8 KiB, unconditional */
  __noinit_end = .;
  ASSERT(__noinit_end - __noinit_start <= 0x2000,
         ".noinit exceeds reserved 8 KiB - increase reservation or shrink ring")

  /*
   * Stack guard page: a 4 KiB region between BSS and the boot stack so a
   * deep stack overflow (deepest secondary core's SP growing past
   * `__boot_stack_start`) lands in the guard rather than silently
   * clobbering BSS.  The guard is reserved as NOLOAD; `vm::install_stack_guard()`
   * remaps it as access-fault so any read/write triggers a synchronous
   * abort the kernel can diagnose.
   */
  . = ALIGN(4096);
  __stack_guard_start = .;
  . = . + 0x1000;
  __stack_guard_end = .;

  . = ALIGN(4096);
  .boot_stack (NOLOAD) : {
    *(.boot_stack)
  }

  . = ALIGN(4096);
  __heap_start = .;
  . = . + 0x00100000;
  __heap_end = .;
}
