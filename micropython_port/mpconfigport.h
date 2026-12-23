#pragma once

// ─── NexusAI OS MicroPython port configuration ───────────────────────────────────
// Target: AArch64 bare-metal (aarch64-unknown-none)
// Based on MicroPython's minimal port; strips everything not needed for an
// embedded kernel scripting layer.

#include <stdint.h>
#include <stddef.h>

// Value representation: standard 3-bit tag scheme
#define MICROPY_OBJ_REPR                    (MICROPY_OBJ_REPR_A)

// Core VM features
#define MICROPY_ENABLE_COMPILER             (1)
#define MICROPY_ENABLE_GC                   (1)
// Heap is 32 MiB (MICROPY_GC_HEAP_SIZE below).  A zero threshold makes
// gc_alloc() run a collection on EVERY allocation, which during an
// interactive GUI event loop fires GC mid-frame while live mp_code_state_t
// structs are on the C stack — the conservative scan can fail to find
// them and free the bytecode buffer, producing a non-canonical
// code_state->ip and a data-abort in the bytecode VM unwinder.
// 65536 means: allocate roughly 64 KiB before the next forced collection.
// DO NOT raise this: an experiment at 1M blocks (~16 MiB) crashed on-board
// with EC=0x21 (branch to NULL) — the frequent allocation-driven collects
// are part of the stale-GC-block crash mitigation (see the
// nexusai_gc_lock_pending comment in nexusai_mp.c). The GUI frame-time cost
// of collects is instead managed by throttling the EXPLICIT per-step
// collect in gui.py's event loop (~1/s), which measurement showed was the
// dominant term (GUIPERF gc_ms).
#define MICROPY_GC_ALLOC_THRESHOLD          (65536)
#define MICROPY_HELPER_REPL                 (1)
#define MICROPY_REPL_AUTO_INDENT            (0)
#define MICROPY_ENABLE_SOURCE_LINE          (0)

// Error reporting (terse saves flash)
#define MICROPY_ERROR_REPORTING             (MICROPY_ERROR_REPORTING_TERSE)
#define MICROPY_WARNINGS                    (0)

// Numeric types
#define MICROPY_FLOAT_IMPL                  (MICROPY_FLOAT_IMPL_FLOAT)
#define MICROPY_LONGINT_IMPL                (MICROPY_LONGINT_IMPL_NONE)

// f-strings.  Default is OFF at this ROM level (CORE_FEATURES), which makes
// every `f"..."` a bare `SyntaxError: invalid syntax` with no line number
// (MICROPY_ENABLE_SOURCE_LINE is 0).  The local code model emits f-strings
// idiomatically -- two of three synthesis attempts on 2026-09-14 died on one,
// and the repair loop could not converge because the error named neither the
// construct nor the line.  Cheaper to support the syntax than to police it.
#define MICROPY_PY_FSTRINGS                 (1)

// Strings / qstr
#define MICROPY_QSTR_BYTES_IN_HASH          (1)
#define MICROPY_ALLOC_PATH_MAX              (128)

// Use NLR via AArch64 assembly (py/nlraarch64.S) – no setjmp needed
#define MICROPY_NLR_SETJMP                  (0)

// Internal stdlib replacements (no libc)
#define MICROPY_USE_INTERNAL_ERRNO          (1)
#define MICROPY_USE_INTERNAL_PRINTF         (1)
#define MICROPY_DEBUG_PRINTERS              (0)

// Enable the full set of Python special methods (__mul__, __truediv__, __pow__,
// __rmul__, etc.) required by ndarray arithmetic.
// Without these the binary op dispatch table has 0 for these ops and
// user-defined __mul__ etc. are silently ignored → "unsupported type for operator".
#define MICROPY_PY_ALL_SPECIAL_METHODS      (1)
#define MICROPY_PY_REVERSE_SPECIAL_METHODS  (1)

// async / await (2026-12-14): on, for the `asyncio` scheduler in
// micropython_port/asyncio.py (cooperative tasks on the one thread; the
// voice calls run other tasks between two tokens).
#define MICROPY_PY_ASYNC_AWAIT              (1)
// Disable language features we don't need
#define MICROPY_PY_ATTRTUPLE                (0)
// Standard modules (2026-12-22, operator request): math, collections, re,
// random and binascii are the stock MicroPython ones (re is nx_modre.c); `hashlib` and `base64`
// are Python files on top of `_crypto` and binascii.  The stock hashlib stays
// OFF: it would bring a second SHA-256 next to the kernel's.  Floats are
// single precision, so math carries about 7 digits.
#define MICROPY_PY_COLLECTIONS              (1)
#define MICROPY_PY_COLLECTIONS_DEQUE        (1)
#define MICROPY_PY_COLLECTIONS_ORDEREDDICT  (1)
#define MICROPY_PY_MATH                     (1)
#define MICROPY_PY_MATH_CONSTANTS           (1)
#define MICROPY_PY_MATH_SPECIAL_FUNCTIONS   (1)
#define MICROPY_PY_MATH_FACTORIAL           (1)
#define MICROPY_PY_MATH_ISCLOSE             (1)
#define MICROPY_PY_RE                       (1)   // the port's own nx_modre.c
#define MICROPY_PY_BINASCII                 (1)
#define MICROPY_PY_BINASCII_CRC32           (0)   // upstream exports it only with `deflate`
#define MICROPY_PY_BUILTINS_BYTES_HEX       (1)   // binascii.hexlify / unhexlify
#define MICROPY_PY_HASHLIB                  (0)
// `random` is seeded from the kernel at import (BUILTIN_INIT calls the
// module's __init__).  It is a small predictable generator: never for keys.
#define MICROPY_PY_RANDOM                   (1)
#define MICROPY_PY_RANDOM_EXTRA_FUNCS       (1)
#define MICROPY_MODULE_BUILTIN_INIT         (1)
extern unsigned int nexusai_random_seed(void);
#define MICROPY_PY_RANDOM_SEED_INIT_FUNC    (nexusai_random_seed())
#define MICROPY_PY_CMATH                    (0)
// JSON requires the stock StringIO type. Keep every open() spelling routed to
// the port's audited whole-file object, never an extmod/VFS implementation.
#define MICROPY_PY_IO                       (1)
// NXSK model persistence uses the stock bounded JSON parser/serializer.
#define MICROPY_PY_JSON                     (1)
// struct + memoryview (2026-11-04, I2C/SPI app access spec, operator
// decision): stock sensor drivers unpack register bytes with `struct` and
// read into `memoryview` slices of a bytearray (machine.I2C.readfrom_into
// et al. accept them through the buffer protocol).  Image-size delta is in
// the enabling commit message.
#define MICROPY_PY_STRUCT                   (1)

// open() builtin (2026-10-26): the port registers its own whole-file object
// over the _os FFI (nexusai_mp.c). With stock I/O enabled for JSON/StringIO,
// the core's mp_builtin_open_obj references must resolve to that same object;
// this alias keeps builtin open and io.open on the capability/ACL-gated path.
// The extern uses the struct tag because the mp_obj_fun_builtin_var_t typedef
// does not exist yet at mpconfig include time.
struct _mp_obj_fun_builtin_var_t;
extern const struct _mp_obj_fun_builtin_var_t nexusai_open_obj;
#define mp_builtin_open_obj nexusai_open_obj
#define MICROPY_PORT_BUILTINS \
    { MP_ROM_QSTR(MP_QSTR_open), MP_ROM_PTR(&nexusai_open_obj) },
#define MICROPY_PY_SYS                      (1)
#define MICROPY_PY_SYS_SETTRACE             (0)
// sys sub-features: enable what makes sense for a bare-metal embedded port
#define MICROPY_PY_SYS_EXIT                 (1)   // sys.exit() raises SystemExit
#define MICROPY_PY_SYS_ARGV                 (1)   // sys.argv list
#define MICROPY_PY_SYS_MODULES              (1)   // sys.modules dict
#define MICROPY_PY_SYS_EXC_INFO             (0)   // Python 2 heritage
#define MICROPY_PY_SYS_EXECUTABLE           (0)   // Unix-only
#define MICROPY_PY_SYS_ATEXIT               (0)
// Keep sys.path enabled so MicroPython can search the built-in `.frozen`
// prefix before falling back to the port import hooks.
#define MICROPY_PY_SYS_PATH                 (1)
// The port provides mp_import_stat/mp_lexer_new_from_file for embedded and
// filesystem-backed modules, so external import support is required.
#define MICROPY_ENABLE_EXTERNAL_IMPORT      (1)
// sys.stdin/stdout/stderr require MICROPY_PY_IO; keep disabled
#define MICROPY_PY_SYS_STDFILES             (0)
// version / byteorder / implementation are always present when MICROPY_PY_SYS=1
// platform string
#define MICROPY_PY_SYS_PLATFORM             "nexusai"
// Expose the `gc` module so the GUI event loop can force a collection at
// frame boundaries instead of having gc_alloc() trigger mid-frame while
// live mp_code_state_t structs are on the C stack.
#define MICROPY_PY_GC                       (1)
#define MICROPY_PY_ARRAY                    (1)
#define MICROPY_PY_BUILTINS_BYTEARRAY       (1)
#define MICROPY_PY_BUILTINS_MEMORYVIEW      (1)  // 2026-11-04, see MICROPY_PY_STRUCT
#define MICROPY_PY_BUILTINS_ENUMERATE       (1)
#define MICROPY_PY_BUILTINS_FILTER          (1)
#define MICROPY_PY_BUILTINS_FROZENSET       (1)
#define MICROPY_PY_BUILTINS_STR_PARTITION   (1)
#define MICROPY_PY_BUILTINS_STR_CENTER      (1)
#define MICROPY_PY_BUILTINS_STR_SPLITLINES  (1)
#define MICROPY_PY_BUILTINS_REVERSED        (1)
#define MICROPY_PY_BUILTINS_SET             (1)
#define MICROPY_PY_BUILTINS_SLICE           (1)
// 2026-12-22: on.  Without it gui.py used a stand-in class that this VM never
// calls (`label.text = "x"` changed nothing on screen) and `import medimage`
// died with a NameError.
#define MICROPY_PY_BUILTINS_PROPERTY        (1)
#define MICROPY_PY_BUILTINS_MIN_MAX         (1)
#define MICROPY_PY_BUILTINS_COMPLEX         (0)
#define MICROPY_PY_BUILTINS_INPUT           (1)
#define MICROPY_PY___FILE__                 (0)
#define MICROPY_MODULE_WEAK_LINKS           (0)
// 2026-12-22: on (the upstream default): str.encode, bytes.decode,
// namedtuple('P', 'x y'), StringIO as a context manager, str % checks.
#define MICROPY_CPYTHON_COMPAT              (1)
// math, random, collections and binascii hand a name they do not have to
// _mathx.py, _randomx.py, _collectionsx.py (nexusai_mp.c, stdlibx_attr).
#define MICROPY_MODULE_ATTR_DELEGATION      (1)
#define MICROPY_STREAMS_NON_BLOCK           (0)
#define MICROPY_CAN_OVERRIDE_LOCALE         (0)
#define MICROPY_PY_STR_BYTES_CMP_WARN       (0)

// GC heap lives in a static char[] inside nexusai_mp.c.
// 32 MiB (was 128 MiB): gc.collect() sweep time is heap-size-proportional
// and the 128 MiB heap cost a measured 172-177 ms stop-the-world pause
// every ~4 s on the Orange Pi 5B GUI — a visible recurring frame hitch.
// 32 MiB comfortably fits the GUI demo + numpy.py + LLM chat working sets
// while cutting the pause to roughly a quarter. If a workload genuinely
// overflows (MemoryError after a heap-full collect), raise in 2x steps.
#define MICROPY_GC_HEAP_SIZE                (32UL * 1024 * 1024)

// ─── Python execution stack (pystack) ────────────────────────────────────────
// Enables a fixed-size, separately-managed pool for `mp_code_state_t`
// (one per Python function call frame).  With this OFF, code_state is
// allocated from the GC heap; the conservative GC scan must find a live
// pointer to each code_state during every collection, and on a bare-metal
// AArch64 port we observed the scan miss code_state pointers held in
// callee-saved registers across deep recursion (EC=0x25 / FAR=-1 or
// FAR=0x0080008000800080 in mp_execute_bytecode's exception walker and
// main opcode-fetch).
//
// PYSTACK puts code_state in a stack-discipline pool that the GC never
// touches, eliminating the race entirely.  Cost: a fixed buffer (sized
// below) that must be large enough for the deepest Python call chain.
//
// 1 MiB supports comfortably more than 100 nested frames at our typical
// per-frame size (~8 KiB for state[] + headers); GUI demo recursion
// peaks at ~7 frames so headroom is 100×.
//
// Earlier this session was bumped to 8 MiB on the theory that the
// agent-generated `import gui` of the 6070-line `gui.py` overflowed
// the pool, but the same `EC=0x25 / FAR=non-canonical` trap kept
// firing post-bump.  Reverting to the operator-reported "was
// working" size — the trap reproduces at the same address with the
// same value regardless of pystack capacity, which rules out
// capacity exhaustion as the cause.
#define MICROPY_ENABLE_PYSTACK              (1)
#define MICROPY_PYSTACK_ALIGN               (8)
#define MICROPY_PYSTACK_SIZE                (1024UL * 1024)

// ─── C-stack recursion guard — ENABLED (2026-09-29, SVC) ─────────────────────
// History: briefly enabled, then disabled because MP_STACK_CHECK compares
// against `stack_top`, which this port re-anchors only inside the
// nexusai_micropython_exec*() wrappers, and "Python that runs from another
// entry/stack (background GUI poll, callbacks)" checked a stale anchor.
// Re-verified 2026-09-29: every VM entry in the tree now goes through an
// anchoring wrapper — nexusai_micropython_exec/_single/_repl/_complete
// (nexusai_mp.c), including poll_background_gui, which calls
// nexusai_micropython_exec; `grep -n mp_call_function micropython_port/*.c`
// finds only the one inside nexusai_micropython_exec_inner.  Python-function
// recursion was already bounded by the pystack (py/pystack.c); this bounds
// NATIVE recursion (repr/print/compare of deep containers), which overran
// the 4 MiB core-0 stack and corrupted kernel state (python-runtime-gui-03).
// The 1 MiB limit (NEXUSAI_MP_RECURSION_LIMIT_BYTES) stays below
// svc::PUMP_MAX_PY_STACK_BYTES so the VM hook can always pump.  board-verify
// (batch B8): GUI demo + agent GUI launch must not raise spurious
// RecursionError.
#define MICROPY_STACK_CHECK                 (1)

// ─── Script preemption hook (2026-09-29, SVC) ───────────────────────────────
// python-runtime-gui-03 / reliability-resilience-v04: a `while True: pass`
// used to hang the console and — with the service loop gated on
// interpreter_busy — every listener, until power cycle.  Every
// MICROPY_VM_HOOK_COUNT backward branches / returns the VM calls
// nexusai_vm_hook_c() (nexusai_mp.c) → Rust svc::vm_hook: services the
// network listeners, raises KeyboardInterrupt on UART Ctrl-C or when the
// per-exec wall-clock budget runs out.  256 keeps the hook to one counter
// decrement on the hot path; the Rust side is itself time-gated (2 ms).
#define MICROPY_KBD_EXCEPTION               (1)
// uncatchable abort for scripts that swallow KeyboardInterrupt (svc_policy ABORT_GRACE_MS)
#define MICROPY_ENABLE_VM_ABORT             (1)
#define MICROPY_VM_HOOK_COUNT               (256)
#define MICROPY_VM_HOOK_INIT static unsigned int vm_hook_divisor = MICROPY_VM_HOOK_COUNT;
#define MICROPY_VM_HOOK_POLL if (--vm_hook_divisor == 0) { \
        vm_hook_divisor = MICROPY_VM_HOOK_COUNT; \
        extern void nexusai_vm_hook_c(void); \
        nexusai_vm_hook_c(); \
}
#define MICROPY_VM_HOOK_LOOP                MICROPY_VM_HOOK_POLL
#define MICROPY_VM_HOOK_RETURN              MICROPY_VM_HOOK_POLL

// ─── Native integer types for AArch64 ────────────────────────────────────────
// On AArch64, intptr_t = long (64-bit).  MicroPython does NOT define
// `mp_int_t` / `mp_uint_t` in `py/mpconfig.h` — the port is expected
// to typedef them (see `examples/embed/port/mpconfigport.h` in the
// MicroPython tree for the canonical pattern).  The previous comment
// here claimed mpconfig.h would set them from `MP_INT_TYPE`; that
// macro does not exist in any MicroPython release we build against
// and the missing typedefs caused `unknown type name 'mp_int_t'` /
// `'mp_uint_t'` errors across `py/obj.h`, `py/misc.h`, `py/qstr.h`,
// etc. as soon as `third_party/micropython` was cloned.
typedef intptr_t     mp_int_t;
typedef uintptr_t    mp_uint_t;
typedef long         mp_off_t;

#define MP_SSIZE_MAX    (0x7fffffffffffffffL)
#define UINT_FMT        "%lu"
#define INT_FMT         "%ld"

// ─── Platform print → UART HAL ───────────────────────────────────────────────
// mp_hal_stdout_tx_strn is declared in py/mphal.h (returns mp_uint_t); we only
// need to define the macro that wires it into the core print subsystem.
#define MP_PLAT_PRINT_STRN(str, len) mp_hal_stdout_tx_strn(str, len)

// The 'onnx' module is registered via MP_REGISTER_MODULE() in nexusai_mp.c.
// That is the mechanism used by this MicroPython version (makemoduledefs.py
// scans for MP_REGISTER_MODULE() and generates moduledefs.h entries).

// Refuse to compile if FROZEN_MANIFEST was accidentally re-enabled in the
// Makefile.  An empty frozen manifest still injects
// -DMICROPY_MODULE_FROZEN_MPY=1 which enables
// MICROPY_EMIT_BYTECODE_USES_QSTR_TABLE=1.  With that flag, DECODE_QSTR
// emits LDRH W3,[X1,X2,LSL#1] using a GC-heap qstr_table; if the table is
// freed the CPU takes an EC=0x25 data abort (root cause of the gui.py
// mouse_state_word() crash, X1=0x8B011C4192401802, X2=0x13D813).
#if defined(MICROPY_MODULE_FROZEN_MPY) && MICROPY_MODULE_FROZEN_MPY
#error "FROZEN_MANIFEST must NOT be set in the Makefile for this port — see frozen_manifest.py for details"
#endif
