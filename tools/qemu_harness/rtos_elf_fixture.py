"""Deterministic static AArch64 ELFs used by the RTOS launch gates."""

import struct


def elf_image(code: bytes) -> bytes:
    vaddr = 0x100000000
    ident = b"\x7fELF" + bytes([2, 1, 1, 0]) + bytes(8)
    header = struct.pack(
        "<16sHHIQQQIHHHHHH",
        ident,
        2,
        183,
        1,
        vaddr,
        64,
        0,
        0,
        64,
        56,
        1,
        0,
        0,
        0,
    )
    program = struct.pack(
        "<IIQQQQQQ",
        1,
        5,
        0x1000,
        vaddr,
        vaddr,
        len(code),
        len(code),
        0x1000,
    )
    return header + program + bytes(0x1000 - len(header) - len(program)) + code


def build_hello_elf() -> bytes:
    message = b"rtos exec: EL0 PASS\n"
    instructions = [
        0xD2800401,  # movz x1, #0x20 (message offset)
        0xF2C00021,  # movk x1, #1, lsl #32
        0xD2800020,  # mov x0, #1 (stdout)
        0xD2800002 | (len(message) << 5),  # mov x2, #len(message)
        0xD2800028,  # mov x8, #1 (SYS_WRITE)
        0xD4000001,  # svc #0
        0xD2800008,  # mov x8, #0 (SYS_EXIT)
        0xD4000001,  # svc #0
    ]
    code = b"".join(struct.pack("<I", instruction) for instruction in instructions) + message
    return elf_image(code)


def build_sleep_elf() -> bytes:
    message = b"rtos exec: SLEEP PASS\n"
    instructions = [
        0xD286C000,  # movz x0, #0x3600
        0xF2A2DDC0,  # movk x0, #0x16e, lsl #16 (24,000,000 ticks)
        0xD28033E8,  # mov x8, #415 (SYS_RTOS_SLEEP)
        0xD4000001,  # svc #0
        0xD2800681,  # movz x1, #0x34 (message offset)
        0xF2C00021,  # movk x1, #1, lsl #32
        0xD2800020,  # mov x0, #1 (stdout)
        0xD2800002 | (len(message) << 5),  # mov x2, #len(message)
        0xD2800028,  # mov x8, #1 (SYS_WRITE)
        0xD4000001,  # svc #0
        0xD2800540,  # mov x0, #42 (exit status)
        0xD2800008,  # mov x8, #0 (SYS_EXIT)
        0xD4000001,  # svc #0
    ]
    code = b"".join(struct.pack("<I", instruction) for instruction in instructions) + message
    return elf_image(code)


def build_args_elf() -> bytes:
    passed = b"rtos exec: ARGS PASS\n"
    instructions = [
        0xF9400421,  # ldr x1, [x1, #8] (argv[1])
        0xD2800020,  # mov x0, #1 (stdout)
        0xD2800042,  # mov x2, #2 (print the actual argument)
        0xD2800028,  # mov x8, #1 (SYS_WRITE)
        0xD4000001,  # svc #0
        0xD2800701,  # movz x1, #0x38 (message offset)
        0xF2C00021,  # movk x1, #1, lsl #32
        0xD2800020,  # mov x0, #1
        0xD2800002 | (len(passed) << 5),  # mov x2, #len(passed)
        0xD2800028,  # mov x8, #1
        0xD4000001,  # svc #0
        0xD2800540,  # mov x0, #42
        0xD2800008,  # mov x8, #0
        0xD4000001,  # svc #0
    ]
    code = b"".join(struct.pack("<I", instruction) for instruction in instructions) + passed
    return elf_image(code)
