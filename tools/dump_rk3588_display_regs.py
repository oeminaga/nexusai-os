#!/usr/bin/env python3
# Dump the live RK3588 display-path registers (VOP2 + CRU dclk + hdptx0 PHY) so a
# KNOWN-GOOD config (e.g. Armbian/Linux whose HDMI works on this exact board) can
# be diffed against the NexusAI bare-metal config. Run as root on the board.
#
#   sudo python3 dump_rk3588_display_regs.py > armbian_regs.txt
#
# Reads via /dev/mem. If it errors with "Operation not permitted", reboot with the
# kernel cmdline arg  iomem=relaxed  (edit /boot/armbianEnv.txt: add
#   extraargs=iomem=relaxed
# then reboot) and re-run.
import mmap, os, struct, sys

PAGE = 0x1000

def read_range(base, length):
    """Return list of (addr, u32) over [base, base+length), page-mmapped."""
    out = []
    fd = os.open("/dev/mem", os.O_RDONLY | os.O_SYNC)
    try:
        start = base & ~(PAGE - 1)
        off = base - start
        span = ((off + length + PAGE - 1) // PAGE) * PAGE
        mm = mmap.mmap(fd, span, mmap.MAP_SHARED, mmap.PROT_READ, offset=start)
        try:
            for a in range(0, length, 4):
                (v,) = struct.unpack("<I", mm[off + a: off + a + 4])
                out.append((base + a, v))
        finally:
            mm.close()
    finally:
        os.close(fd)
    return out

# (name, base, length) — the registers that matter for the shear/flutter.
REGIONS = [
    # VOP2 (0xFDD90000): sys/cfg_done + DSP_IF + overlay(incl DLY_NUM 0x6F0/0x6F8)
    ("VOP2_SYS",        0xFDD90000, 0x40),
    ("VOP2_OVL",        0xFDD90600, 0x100),   # OVL_LAYER_SEL 0x604, PORT_SEL 0x608, DLY_NUM 0x6F0/0x6F4/0x6F8
    ("VOP2_VP0",        0xFDD90C00, 0x60),     # VP0 dsp_ctrl/timing/post-scaler/bcsh
    ("VOP2_CLUSTER0",   0xFDD91000, 0x110),    # cluster win0 + ctrl + afbc
    ("VOP2_ESMART0",    0xFDD91800, 0x60),     # esmart0 region0
    # CRU (0xFD7C0000): CLKSEL (dclk_vop0 mux/div around CON111/112) + CLKGATE vop
    ("CRU_CLKSEL",      0xFD7C0000 + 0x300 + 110*4, 0x20),  # CON110..117
    ("CRU_CLKGATE52",   0xFD7C0000 + 0x800 + 52*4,  0x10),  # vop/dclk gates
    ("CRU_SOFTRST52",   0xFD7C0000 + 0xA00 + 52*4,  0x10),  # vop/bridge resets
    # hdptx0 Samsung PHY (0xFED60000): CMN ROPLL config + LNTOP lane config
    ("HDPTX_CMN",       0xFED60000 + 0x140, 0x140),  # CMN_REG(0x50..0x90)
    ("HDPTX_LNTOP",     0xFED60000 + 0x800, 0x40),   # LNTOP_REG(0x200..)
]

def main():
    for name, base, length in REGIONS:
        print(f"\n## {name}  base=0x{base:08X} len=0x{length:X}")
        try:
            for addr, val in read_range(base, length):
                print(f"0x{addr:08X}: 0x{val:08X}")
        except PermissionError:
            print("  !! PermissionError reading /dev/mem — reboot with iomem=relaxed (see header)")
            return
        except Exception as e:  # noqa
            print(f"  !! error: {e}")

if __name__ == "__main__":
    main()
