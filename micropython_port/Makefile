# NexusAI OS MicroPython port
# Output: $(BUILD)/libmicropython.a
# Usage: make -C micropython_port MP_ROOT=<abs-micropython> BUILD=<abs-output> lib

MP_ROOT ?= ../third_party/micropython
BUILD   ?= ../third_party/micropython_lib

# Step 1: MicroPython core environment
# mkenv.mk auto-sets TOP from its own location (= MP_ROOT) and respects our BUILD.
include $(MP_ROOT)/py/mkenv.mk

# Step 2: qstr scanning config (must come before py.mk)
QSTR_DEFS      = qstrdefsport.h
QSTR_GLOBAL_DEPENDENCIES += Makefile mpconfigport.h
# FROZEN_MANIFEST intentionally unset: an empty manifest still causes
# mkrules.mk to inject -DMICROPY_MODULE_FROZEN_MPY=1, which enables
# MICROPY_EMIT_BYTECODE_USES_QSTR_TABLE=1.  With that flag active, every
# DECODE_QSTR in the bytecode VM does LDRH W3,[X1,X2,LSL#1] where X1 =
# context->constants.qstr_table.  If that GC-allocated table is ever
# collected (or the context pointer is wrong), the CPU takes an EC=0x25
# data abort.  gui.py is compiled at runtime via mp_lexer_new_from_str_len
# (not frozen), so the frozen-module machinery buys nothing here but does
# introduce the qstr-table crash hazard.  Leave FROZEN_MANIFEST unset so
# qstrs stay inline in bytecode (pre-MICROPY_PERSISTENT_CODE behaviour).
MPY_CROSS_FLAGS += -msmall-int-bits=63
MPY_TOOL_FLAGS += -mlongint-impl=none

# Step 3: Core object list — populates PY_CORE_O and QSTR generation rules
include $(TOP)/py/py.mk

# Step 4: Cross-compiler for AArch64 bare-metal
# aarch64-elf-gcc (Homebrew) is a bare-metal GCC that targets AArch64 natively.
# It does NOT ship libc headers, so we supply libc_include/ stubs.
# 2026-09-29 (CI gap plan Task 3): prefix is overridable so Linux CI can use
# the distro's aarch64-linux-gnu- GCC (set by .github/actions/setup-micropython).
# The default is unchanged, so the Mac build of the shipped images is identical.
CROSS_COMPILE ?= aarch64-elf-
CC = $(CROSS_COMPILE)gcc
AR = $(CROSS_COMPILE)ar
# A *-linux-gnu GCC defaults to PIE and to out-of-line LSE atomics
# (__aarch64_ldadd4_acq_rel … from libgcc, which the kernel never links);
# force the bare-metal defaults.  Empty (no-op) for aarch64-elf-gcc.
ifneq ($(findstring linux,$(CROSS_COMPILE)),)
CFLAGS_LINUX_GCC_BAREMETAL = -fno-pie -mno-outline-atomics
endif

# Absolute path to libc headers.
# $(abspath .) is evaluated at parse time; since make -C micropython_port runs
# with CWD = micropython_port/, this correctly points to micropython_port/libc_include.
LIBC := $(abspath .)/libc_include

INC += -I$(LIBC)
INC += -I.
INC += -I$(TOP)
INC += -I$(BUILD)

CFLAGS  = $(INC)
CFLAGS += -ffreestanding -fno-stack-protector -nostdlib
# Force-include alloca.h so __builtin_alloca alias is visible to all translation
# units (needed by pystack.h which uses alloca() without an explicit include).
CFLAGS += -include $(LIBC)/alloca.h
CFLAGS += -Os -DNDEBUG
# -DNDEBUG keeps MicroPython's 357 internal asserts as no-ops.
# Enabling them caused a different problem: many MicroPython
# asserts check invariants that don't always hold during normal
# operation (e.g. transient states during exception unwinding),
# and our bare-metal `assert.h` calls `nexusai_assert_fail` which
# halts the calling core via WFI — so any spurious assert
# completely freezes the kernel.  Keep them suppressed; targeted
# bounds checks can be added directly to the specific call sites
# we want to diagnose (e.g. `mp_pystack_free`) rather than via
# the global assert mechanism.
CFLAGS += -fdata-sections -ffunction-sections
CFLAGS += -std=gnu99
CFLAGS += -Wall
CFLAGS += -Wno-unused-parameter
CFLAGS += -Wno-missing-field-initializers
CFLAGS += -Wno-unused-variable
CFLAGS += -Wno-error
CFLAGS += -Wno-builtin-declaration-mismatch
CFLAGS += $(CFLAGS_LINUX_GCC_BAREMETAL)

# IMPORT_DIAG=1: re-enable the MP_IMPORT_DIAG import-path trace in
# nexusai_mp.c (2026-05-31 GC-corruption instrumentation, default-OFF since
# 2026-10-23 — it spammed the operator console on every mp_import_stat).
ifeq ($(IMPORT_DIAG),1)
CFLAGS += -DNEXUSAI_IMPORT_DIAG
endif

# Use the host native preprocessor for QSTR scanning.
# mkrules.mk captures QSTR_GEN_CFLAGS := $(CFLAGS) using := (immediate) so whatever
# is in CFLAGS at include time becomes QSTR_GEN_CFLAGS.  The host cc -E has its own
# system headers so it does not need our fake_libc stubs.
CPP = cc -E

# Step 5: Port source files
SRC_C += mphalport.c
SRC_C += nexusai_mp.c
SRC_C += $(TOP)/shared/runtime/gchelper_generic.c
# NXSK model persistence: this minimal port does not inherit the full extmod
# object list, so the enabled stock JSON module must be linked explicitly.
SRC_C += $(TOP)/extmod/modjson.c
# Standard modules (2026-12-22).  nx_modre.c is the port's own `re`.
STDLIB_C  = nx_modre.c
STDLIB_C += $(TOP)/extmod/modrandom.c
STDLIB_C += $(TOP)/extmod/modbinascii.c
SRC_C += $(STDLIB_C)
# Only the float functions Rust's compiler_builtins does NOT export.  Adding
# the rest of lib/libm would put strong expf/sinf/... symbols over the weak
# ones the kernel's own Rust code uses and change model arithmetic.
SRC_C += $(addprefix $(TOP)/lib/libm/, acoshf.c asinhf.c atanhf.c \
	sf_modf.c sf_frexp.c kf_sin.c kf_cos.c erf_lgamma.c wf_lgamma.c)

ifneq ($(FROZEN_MANIFEST),)
SRC_C += $(BUILD)/frozen_content.c
endif

SRC_QSTR += mphalport.c nexusai_mp.c $(TOP)/extmod/modjson.c $(STDLIB_C)

# Step 5.5: Embed numpy.py / pandas.py as C byte-arrays so the kernel can
# serve them via mp_import_stat + mp_lexer_new_from_file at runtime.
#
# Headers must exist before MicroPython's QSTR scanner pre-processes nexusai_mp.c,
# so we generate them at Makefile parse time (not as a deferred rule).
# gen_headers.py writes only when content changes → avoids spurious rebuilds.
$(shell python3 gen_headers.py $(BUILD))

# Explicit dependency so nexusai_mp.o is recompiled whenever the headers change.
# Every header gen_headers.py emits (generated above, at parse time, so the
# wildcard sees them).  The hand-kept list this replaces had drifted —
# nexusdoc_src.h and ui_src.h were missing (2026-11-03).
$(BUILD)/nexusai_mp.o: $(wildcard $(BUILD)/*_src.h)

# Step 6: Full object list
OBJ  = $(PY_CORE_O)
OBJ += $(addprefix $(BUILD)/, $(SRC_C:.c=.o))

# Step 7: mkrules.mk already defines the `lib` target and LIBMICROPYTHON = libmicropython.a
.DEFAULT_GOAL := lib

include $(TOP)/py/mkrules.mk
