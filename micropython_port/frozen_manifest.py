# Intentionally empty — and FROZEN_MANIFEST is intentionally NOT set in Makefile.
#
# `gui.py` is provided by the NexusAI virtual-module loader in
# `nexusai_mp.c` (`gui_src`). Keeping a second frozen copy here can route
# import through frozen-module machinery and bypass our diagnostics path.
#
# IMPORTANT: Do NOT set FROZEN_MANIFEST in Makefile even to point at this
# file.  An empty manifest still causes mkrules.mk to inject
# -DMICROPY_MODULE_FROZEN_MPY=1, which enables
# MICROPY_EMIT_BYTECODE_USES_QSTR_TABLE=1.  That flag changes every
# DECODE_QSTR in the bytecode VM to an indexed table lookup
# (LDRH W3, [X1, X2, LSL #1]).  Modules compiled at runtime (like gui.py)
# allocate their qstr_table on the GC heap; if that allocation is ever
# freed or misidentified as garbage the CPU takes an EC=0x25 data abort
# (observed: X1=0x8B011C4192401802, X2=0x13D813).
