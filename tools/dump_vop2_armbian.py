#!/usr/bin/env python3
# Run as ROOT on Armbian WHILE it is showing the clean 1920x2160 image:
#   sudo python3 dump_vop2_armbian.py
# Dumps the RK3588 VOP2 register state so we can diff it against the bare-metal
# skeleton and find exactly what makes Armbian clean (vs our sheared) output.
import mmap, struct

VOP = 0xFDD90000
f = open('/dev/mem', 'r+b', 0)
m = mmap.mmap(f.fileno(), 0x2000, offset=VOP)


def r(off):
    return struct.unpack('<I', m[off:off + 4])[0]


def d(label, off):
    print('%-26s @%08x (+0x%03x) = 0x%08x' % (label, VOP + off, off, r(off)))


print('=== SYS ===')
for n, o in [('reg_cfg_done', 0x00), ('version', 0x04), ('sys_ctrl/auto_gating', 0x08),
             ('dsp_if_en', 0x28), ('dsp_if_ctrl', 0x2c), ('dsp_if_pol', 0x30)]:
    d(n, o)

print('=== OVERLAY ===')
for n, o in [('ovl_ctrl', 0x600), ('layer_sel', 0x604), ('port_sel', 0x608)]:
    d(n, o)

# Full mixer/alpha block: CLUSTER0..3 mix (0x610), MIX0..4 (0x650), HDR (0x6c0),
# VP_BG_MIX (0x6e0+vp*4), dly (0x6f0/0x6f8). These SRC/DST COLOR/ALPHA_CTRL regs are
# the per-layer blend config that makes a window opaque vs transparent — the values
# we need to replicate for the framebuffer window to actually composite.
print('=== MIXERS / ALPHA (0x610..0x6fc) ===')
for o in range(0x610, 0x700, 4):
    d('mix+0x%03x' % o, o)

for vp, base in [('VP0', 0xc00), ('VP1', 0xd00), ('VP2', 0xe00)]:
    print('=== %s (+0x%x) ===' % (vp, base))
    for n, o in [('dsp_ctrl', 0x00), ('dual_disp', 0x04), ('clk_ctrl', 0x0c),
                 ('line_flag', 0x18), ('dsp_bg', 0x2c), ('pre_scan_htiming', 0x30),
                 ('post_dsp_hact', 0x34), ('post_dsp_vact', 0x38), ('post_scl_factor', 0x3c),
                 ('post_scl_ctrl', 0x40), ('dsp_htotal_hs_end', 0x48), ('dsp_hact_st_end', 0x4c),
                 ('dsp_vtotal_vs_end', 0x50), ('dsp_vact_st_end', 0x54)]:
        d('%s_%s' % (vp, n), base + o)

print('=== WINDOWS — find the active plane (enable bit / non-zero mst) ===')
for i in range(4):  # Cluster0..3
    b = 0x1000 + i * 0x200
    print('Cluster%d ctrl0@%08x=0x%08x win0_ctrl0(+0x00 of subwin? +0x10)=0x%08x '
          'yrgb_mst(+0x10)=0x%08x' % (i, VOP + b, r(b), r(b + 0x04), r(b + 0x10)))
for i in range(4):  # Esmart0..3
    b = 0x1800 + i * 0x200
    print('Esmart%d r0_ctl(+0x10)=0x%08x mst(+0x14)=0x%08x vir(+0x1c)=0x%08x '
          'act(+0x20)=0x%08x dsp(+0x24)=0x%08x ctrl0(+0x00)=0x%08x ctrl1(+0x04)=0x%08x' %
          (i, r(b + 0x10), r(b + 0x14), r(b + 0x1c), r(b + 0x20), r(b + 0x24), r(b), r(b + 0x04)))

m.close()
f.close()
