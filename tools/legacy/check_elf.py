import struct

f = open("target/aarch64-unknown-none/debug/nexusai", "rb")
f.seek(40)
shoff = struct.unpack("<Q", f.read(8))[0]
f.seek(58)
shentsize = struct.unpack("<H", f.read(2))[0]
shnum = struct.unpack("<H", f.read(2))[0]
shstrndx = struct.unpack("<H", f.read(2))[0]
f.seek(shoff + shstrndx * shentsize + 24)
shstr_off = struct.unpack("<Q", f.read(8))[0]
shstr_sz = struct.unpack("<Q", f.read(8))[0]
f.seek(shstr_off)
shstrtab = f.read(shstr_sz)
print("=== Sections ===")
for i in range(shnum):
    f.seek(shoff + i * shentsize)
    sh_name = struct.unpack("<I", f.read(4))[0]
    sh_type = struct.unpack("<I", f.read(4))[0]
    sh_flags = struct.unpack("<Q", f.read(8))[0]
    sh_addr = struct.unpack("<Q", f.read(8))[0]
    f.read(8)
    sh_size = struct.unpack("<Q", f.read(8))[0]
    name = shstrtab[sh_name:].split(b"\x00")[0].decode()
    if any(k in name for k in ["dma", "bss", "data", "boot"]):
        print(f"  {name:20s} addr=0x{sh_addr:012x} size=0x{sh_size:08x}")

print("\n=== LOAD segments ===")
f.seek(32)
phoff = struct.unpack("<Q", f.read(8))[0]
f.seek(54)
phsize = struct.unpack("<H", f.read(2))[0]
phnum = struct.unpack("<H", f.read(2))[0]
for i in range(phnum):
    f.seek(phoff + i * phsize)
    data = f.read(phsize)
    ptype, pflags = struct.unpack("<II", data[:8])
    poff, pvaddr, ppaddr, pfilesz, pmemsz = struct.unpack("<5Q", data[8:48])
    if ptype == 1:
        end = pvaddr + pmemsz
        print(f"  vaddr=0x{pvaddr:012x} end=0x{end:012x} filesz=0x{pfilesz:08x} memsz=0x{pmemsz:08x} flags=0x{pflags:x}")
f.close()
