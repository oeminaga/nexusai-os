//  nexusai_mp.c — NexusAI OS MicroPython port: init, exec, and C-stdlib shims
//
//  This file provides:
//    1. nexusai_micropython_init()  – called once from Rust before first use
//    2. nexusai_micropython_exec()  – executes a Python source string
//    3. malloc / free / realloc   – size-prefixed shims that delegate to
//                                   the Rust global allocator via FFI
//    4. Minimal libc shims        – strcmp, strncmp, strchr, nanf, nearbyintf
//    5. MicroPython port stubs    – mp_import_stat, mp_lexer_new_from_file,
//                                   nlr_jump_fail

#include <string.h>
#include <stdint.h>

#include "py/builtin.h"
#include "py/objmodule.h"
#include "py/compile.h"
#include "py/gc.h"
#include "py/lexer.h"
#include "py/mperrno.h"
#include "py/nlr.h"
#include "py/obj.h"
#include "py/repl.h"
#include "py/runtime.h"
#include "py/pystack.h"
#include "py/stackctrl.h"

// Embedded Python source for virtual modules
#include "numpy_src.h"

#include "pandas_src.h"
#include "scipy_src.h"
#include "sklearn_src.h"
#include "skimage_src.h"
#include "lxml_src.h"
#include "shapely_src.h"
#include "tokenizers_src.h"
#include "langchain_src.h"
#include "botocore_src.h"
#include "grpc_src.h"
#include "ui_src.h"
#include "barcode_src.h"
#include "pdf_src.h"
#include "sso_src.h"
#include "doc_src.h"
#include "audio_src.h"
#include "voice_src.h"
#include "machine_src.h"
#include "elevenlabs_src.h"
#include "kubernetes_src.h"
#include "requests_src.h"
#include "asyncio_src.h"
#include "socket_src.h"
#include "server_src.h"
#include "camera_src.h"
#include "display_src.h"
#include "cv2_src.h"
#include "os_src.h"
#include "time_src.h"
#include "nn_src.h"
#include "pip_src.h"
#include "wlan_src.h"
#include "cloud_src.h"
#include "fhir_py_src.h"
#include "hl7_py_src.h"
#include "records_py_src.h"
#include "results_py_src.h"
#include "app_py_src.h"
#include "appmains_py_src.h"
#include "mllp_py_src.h"
#include "medchan_py_src.h"
#include "bluetooth_py_src.h"
#include "ieee11073_py_src.h"
#include "dicom_py_src.h"
#include "medimage_py_src.h"
#include "smart_auth_py_src.h"
#include "demo_medical_protocols_src.h"
#include "gui_src.h"
#include "gui_video_player_src.h"
#include "gui_demo_src.h"
#include "text_echo_src.h"
#include "text_save_src.h"
#include "demo_gui_customization_src.h"
#include "gui_illustration_src.h"
#include "demo_video_interactive_src.h"
#include "demo_native_rag_src.h"
#include "gl_src.h"
#include "agent_os_src.h"
#include "nexusdoc_src.h"
#include "hashlib_src.h"
#include "base64_src.h"
#include "audit_src.h"
#include "webhook_src.h"
#include "_mathx_src.h"
#include "_randomx_src.h"
#include "_collectionsx_src.h"

extern char __text_start;
extern char __text_end;

bool mp_fun_ptr_is_callable(void *ptr) {
    uintptr_t p = (uintptr_t)ptr;
    return p >= (uintptr_t)&__text_start && p < (uintptr_t)&__text_end;
}

// Small built-in utime compatibility shim used by gui.py.
// Keep this inline so import does not depend on filesystem or generated headers.
static const char utime_src[] =
    "_last_ticks_ms = 0\n"
    "def ticks_ms():\n"
    "    global _last_ticks_ms\n"
    "    _last_ticks_ms += 16\n"
    "    return _last_ticks_ms\n"
    "def ticks_diff(a, b):\n"
    "    return int(a) - int(b)\n"
    "def time():\n"
    "    return ticks_ms() // 1000\n"
    "def localtime(_secs=None):\n"
    "    return (1970, 1, 1, 0, 0, 0, 3, 1)\n";
static const unsigned int utime_src_len = sizeof(utime_src) - 1;

// ─── GC heap (dynamically allocated from the page-frame allocator) ──────────
// Allocated once at init time from nexusai_alloc_frames() which carves pages
// from the physical memory region beyond the Rust bump heap.  This allows the
// heap to be arbitrarily large (up to available physical RAM) without bloating
// the kernel BSS section.

extern void *nexusai_alloc_frames(unsigned long bytes);
extern void nexusai_memagent_set_activity(unsigned int code);
static char *gc_heap_ptr = NULL;
#if MICROPY_ENABLE_PYSTACK
static uint8_t *pystack_ptr = NULL;
#endif

// ─── Buffers of the natives ──────────────────────────────────────────────────
// Results are built here before they become Python strings: model answers,
// console output, OMOP rows of a patient.  They were `static` inside each
// native until 2026-12-24.  They stand in ONE object so that
// nexusai_micropython_reset() can clear them all: a script never sees them,
// but patient data must not outlive the app that read it.  A new native with
// a static result buffer puts it here, never inside the function.
#define NEXUSAI_DISP_MAX_MODES 48
static struct {
    char os_run[4096];
    unsigned char llm_chat[8192];
    unsigned char llm_vision[8192];
    unsigned char omop_condition[1024];
    unsigned char omop_drug[1024];
    unsigned char omop_ddl[16384];
    unsigned char omop_ddl_fk[4096];
    unsigned char omop_person[1024];
    unsigned char omop_measurement[1024];
    uint8_t skill_get[4096];
    uint8_t skill_list[4096];
    uint8_t genesis_list[2048];
    uint8_t genesis_spawn[16384];
    unsigned int display_rows[NEXUSAI_DISP_MAX_MODES * 7];
} nx_native_buf;

// ─── Rust allocator bridge ───────────────────────────────────────────────────
// Implemented in src/kernel/python.rs as #[no_mangle] extern "C" functions.

extern void *nexusai_alloc(unsigned int size, unsigned int align);
extern void  nexusai_free(void *ptr, unsigned int size, unsigned int align);

// ─── C stdlib malloc shims (size-prefixed to allow free() without size) ──────
//
// Layout: [ size_t payload_size | padding | <user data> ]
//          ^--- raw pointer returned by nexusai_alloc
//                                          ^--- pointer returned to caller

#define ALLOC_HDR  16u   // sizeof(size_t) rounded up to 16 for alignment
#define ALLOC_ALIGN 16u

void *malloc(size_t size) {
    if (size == 0) {
        size = 1;
    }
    /* Guard against integer overflow before adding the header. */
    if (size > (size_t)-1 - ALLOC_HDR) {
        return NULL;
    }
    size_t total = size + ALLOC_HDR;
    void *raw = nexusai_alloc((unsigned int)total, ALLOC_ALIGN);
    if (!raw) {
        return NULL;
    }
    *(size_t *)raw = size;
    return (char *)raw + ALLOC_HDR;
}

void free(void *ptr) {
    if (!ptr) {
        return;
    }
    void   *raw  = (char *)ptr - ALLOC_HDR;
    size_t  size = *(size_t *)raw;
    nexusai_free(raw, (unsigned int)(size + ALLOC_HDR), ALLOC_ALIGN);
}

void *realloc(void *ptr, size_t new_size) {
    if (!ptr) {
        return malloc(new_size);
    }
    if (!new_size) {
        free(ptr);
        return NULL;
    }
    void  *raw      = (char *)ptr - ALLOC_HDR;
    size_t old_size = *(size_t *)raw;

    void *new_ptr = malloc(new_size);
    if (new_ptr) {
        size_t copy = old_size < new_size ? old_size : new_size;
        memcpy(new_ptr, ptr, copy);
        free(ptr);
    }
    return new_ptr;
}

void *calloc(size_t nmemb, size_t size) {
    /* Guard against nmemb * size overflow. */
    if (nmemb != 0 && size > (size_t)-1 / nmemb) {
        return NULL;
    }
    size_t total = nmemb * size;
    void  *ptr   = malloc(total);
    if (ptr) {
        memset(ptr, 0, total);
    }
    return ptr;
}

// ─── Minimal string functions ─────────────────────────────────────────────────
// GCC freestanding mode doesn't always inline these at -Os; provide them.

int strcmp(const char *s1, const char *s2) {
    while (*s1 && (*s1 == *s2)) {
        s1++; s2++;
    }
    return (unsigned char)*s1 - (unsigned char)*s2;
}

int strncmp(const char *s1, const char *s2, size_t n) {
    while (n && *s1 && (*s1 == *s2)) {
        s1++; s2++; n--;
    }
    if (!n) return 0;
    return (unsigned char)*s1 - (unsigned char)*s2;
}

char *strchr(const char *s, int c) {
    while (*s) {
        if ((unsigned char)*s == (unsigned char)c) return (char *)s;
        s++;
    }
    return (c == 0) ? (char *)s : NULL;
}

// ─── Floating-point helpers ──────────────────────────────────────────────────

float nanf(const char *arg __attribute__((unused))) {
    (void)arg;
    return __builtin_nanf("");
}

double nan(const char *arg __attribute__((unused))) {
    (void)arg;
    return __builtin_nan("");
}

float nearbyintf(float x) {
    return __builtin_nearbyintf(x);
}

double nearbyint(double x) {
    return __builtin_nearbyint(x);
}

// ─── MicroPython port stubs ──────────────────────────────────────────────────

// ─── Virtual module import support ──────────────────────────────────────────
//
// Returns the bare module name given a path like "numpy", "numpy.py",
// or "/some/path/numpy.py" into the caller-provided buffer.
// Returns NULL if the name is empty or too long.
static const char *vmod_name_r(const char *path, char *buf, size_t bufsz) {
    const char *base = path;
    for (const char *p = path; *p; p++) {
        if (*p == '/') base = p + 1;
    }
    size_t len = strlen(base);
    if (len > 3 && strncmp(base + len - 3, ".py", 3) == 0) {
        len -= 3;
    }
    if (len == 0 || len >= bufsz) return NULL;
    memcpy(buf, base, len);
    buf[len] = '\0';
    return buf;
}

extern int nexusai_fs_stat(const unsigned char *path, unsigned int path_len, bool *is_dir_out, unsigned int *size_out);
extern int nexusai_fs_read_file(const unsigned char *path, unsigned int path_len,
    unsigned char *out_buf, unsigned int out_buf_len, unsigned int *out_len);
extern void nexusai_uart_write_bytes(const unsigned char *buf, unsigned int len);
// FAULT (2026-09-29): unrecoverable native faults persist a reset record and
// take the kernel's safe-reset path (kernel::fault::nexusai_fatal) instead of
// spinning in WFI with no output (review APPX reliability-resilience-v05).
extern void nexusai_fatal(unsigned int kind, unsigned long long detail) __attribute__((noreturn));

// Diagnostic landing point for `assert()` failures triggered anywhere in
// the bundled MicroPython source (e.g. the pystack-free bounds check in
// `py/pystack.h:44-45`).  Writes a `MP_ASSERT_FAIL <expr> at <file>:<line>`
// line to the UART, then hands over to the kernel's safe-reset path.  Without
// this, our libc shim's `assert(x)` was a no-op (NDEBUG default), which
// masked silent pystack pointer corruption that surfaced later as an
// `EC=0x25` data abort in `mp_execute_bytecode`'s exception walker.
void nexusai_assert_fail(const char *expr, const char *file, unsigned int line) {
    static const char prefix[] = "\r\nMP_ASSERT_FAIL ";
    static const char at_sep[] = " at ";
    static const char colon[] = ":";
    static const char eol[] = "\r\n";
    nexusai_uart_write_bytes((const unsigned char *)prefix, (unsigned int)(sizeof(prefix) - 1));
    if (expr) {
        nexusai_uart_write_bytes((const unsigned char *)expr, (unsigned int)strlen(expr));
    }
    nexusai_uart_write_bytes((const unsigned char *)at_sep, (unsigned int)(sizeof(at_sep) - 1));
    if (file) {
        nexusai_uart_write_bytes((const unsigned char *)file, (unsigned int)strlen(file));
    }
    nexusai_uart_write_bytes((const unsigned char *)colon, (unsigned int)(sizeof(colon) - 1));
    {
        // Inline u32 → decimal — avoids depending on snprintf.
        char buf[10];
        unsigned int i = 0;
        unsigned int v = line;
        if (v == 0) {
            char c = '0';
            nexusai_uart_write_bytes((const unsigned char *)&c, 1);
        } else {
            while (v > 0 && i < (unsigned int)sizeof(buf)) {
                buf[i++] = (char)('0' + (v % 10));
                v /= 10;
            }
            while (i > 0) {
                i--;
                nexusai_uart_write_bytes((const unsigned char *)&buf[i], 1);
            }
        }
    }
    nexusai_uart_write_bytes((const unsigned char *)eol, (unsigned int)(sizeof(eol) - 1));
    nexusai_fatal(2u, (unsigned long long)line);
}

extern unsigned int nexusai_current_core_id(void);

static void import_diag_write(const char *s) {
    nexusai_uart_write_bytes((const unsigned char *)s, (unsigned int)strlen(s));
}

static void import_diag_write_u32(unsigned int value) {
    char buf[10];
    unsigned int i = 0;
    if (value == 0) {
        char c = '0';
        nexusai_uart_write_bytes((const unsigned char *)&c, 1);
        return;
    }
    while (value > 0 && i < (unsigned int)sizeof(buf)) {
        buf[i++] = (char)('0' + (value % 10));
        value /= 10;
    }
    while (i > 0) {
        i--;
        nexusai_uart_write_bytes((const unsigned char *)&buf[i], 1);
    }
}

// Import-path trace (stat/lexer), part of the 2026-05-31 GC-corruption
// instrumentation.  2026-10-23: default-OFF — it printed on EVERY
// mp_import_stat (3+ lines per import) straight to the operator console with
// a bare '\n' (no '\r'), producing a staircase layout and shoving the REPL
// line editor's prompt mid-line.  Re-enable for bring-up debugging with
// `make build-micropython IMPORT_DIAG=1` (-DNEXUSAI_IMPORT_DIAG).  The
// import_diag_write{,_u32} helpers above stay compiled: the GC-canary and
// QSTR-wild reports (which fire only on actual corruption) share them.
#ifdef NEXUSAI_IMPORT_DIAG
static unsigned int import_diag_emitted = 0;

static void import_diag_emit(const char *stage, const char *name) {
    if (import_diag_emitted >= 96) {
        return;
    }
    import_diag_emitted++;
    import_diag_write("MP_IMPORT_DIAG ");
    import_diag_write(stage);
    import_diag_write(" core=");
    import_diag_write_u32(nexusai_current_core_id());
    import_diag_write(" name=");
    if (name && *name) {
        nexusai_uart_write_bytes((const unsigned char *)name, (unsigned int)strlen(name));
    } else {
        import_diag_write("<empty>");
    }
    import_diag_write("\r\n");
}
#else
static void import_diag_emit(const char *stage, const char *name) {
    (void)stage;
    (void)name;
}
#endif

// ─── GC-heap guard canaries (diagnostic instrumentation, 2026-05-31) ─────────
// The 128 MiB GC heap is obtained from nexusai_alloc_frames(), which is simply
// the Rust global allocator (alloc_zeroed) — the SAME arena that backs the VGA
// framebuffers and every other kernel buffer.  (The comment near `gc_heap_ptr`
// claiming a separate region "beyond the Rust bump heap" is stale/inaccurate.)
// A neighbouring overrun or an aliasing allocation can therefore stomp live GC
// blocks, surfacing later as a wild-pointer Data Abort in whatever MP code next
// dereferences the clobbered block (lexer reader, parse node, code_state).
//
// To catch AND fingerprint the corruptor we over-allocate the heap with a guard
// band on each side, fill the bands with a position-encoded magic, and verify
// them at checkpoints around the import path.  A clobber report shows the bytes
// that overwrote the band, revealing the source (e.g. a 16-bit pixel-fill
// 0x0080008000800080 vs ASCII source text).  This is INSTRUMENTATION, not a
// fix — remove once the root cause is found.
#define NEXUSAI_GC_GUARD_BYTES (64UL * 1024)
static unsigned char *gc_guard_lo = NULL;
static unsigned char *gc_guard_hi = NULL;
static unsigned int   gc_canary_reports = 0;

static unsigned long gc_canary_word(unsigned long i) {
    return 0xA55A0000A55A0000UL + i; // unique, non-pointer-looking, per 8-byte slot
}

static void gc_diag_hex64(unsigned long v) {
    char buf[16];
    static const char hex[] = "0123456789abcdef";
    for (int i = 0; i < 16; i++) {
        buf[15 - i] = hex[v & 0xf];
        v >>= 4;
    }
    nexusai_uart_write_bytes((const unsigned char *)buf, 16);
}

static void gc_guard_fill(unsigned char *band) {
    unsigned long *w = (unsigned long *)band;
    unsigned long n = NEXUSAI_GC_GUARD_BYTES / sizeof(unsigned long);
    for (unsigned long i = 0; i < n; i++) {
        w[i] = gc_canary_word(i);
    }
}

// Non-static diagnostic so vendored py/qstr.c can report a wild qstr-pool
// entry (a `const char*` whose value is non-canonical) the instant it is about
// to be dereferenced by a compare — instead of taking a Data Abort.  Capped so
// a recurring bad entry doesn't flood the UART.  See qstr_find_strn().
void nexusai_qstr_wild_report(unsigned long entry, unsigned long str_ptr,
                              unsigned long slen, unsigned long idx,
                              unsigned long pool_len, unsigned long sorted) {
    static int reported = 0;
    if (reported >= 8) {
        return;
    }
    reported++;
    import_diag_write("QSTR_WILD entry=0x");
    gc_diag_hex64(entry);
    import_diag_write(" str=0x");
    gc_diag_hex64(str_ptr);
    import_diag_write(" slen=0x");
    gc_diag_hex64(slen);
    import_diag_write(" idx=0x");
    gc_diag_hex64(idx);
    import_diag_write(" poollen=0x");
    gc_diag_hex64(pool_len);
    import_diag_write(" sorted=0x");
    gc_diag_hex64(sorted);
    import_diag_write("\n");
}

// Non-static diagnostic so vendored py/pystack.c can report a pystack cursor
// that has been driven outside its pool [start, end] the instant mp_pystack_alloc
// detects it — instead of handing the wild value back as a live `code_state` and
// taking a Data Abort in mp_execute_bytecode (FAR=0x3860692651000408, EC=0x25).
// assert() is a no-op in this port (-DNDEBUG + bare-metal libc), so the pystack
// bounds checks must be explicit, call-site C (see libc_include/assert.h).
// Capped so a recurring corruption doesn't flood the UART.
void nexusai_pystack_corrupt_report(unsigned long cur, unsigned long start,
                                    unsigned long end, unsigned long n_bytes) {
    static int reported = 0;
    if (reported >= 8) {
        return;
    }
    reported++;
    import_diag_write("PYSTACK_CORRUPT cur=0x");
    gc_diag_hex64(cur);
    import_diag_write(" start=0x");
    gc_diag_hex64(start);
    import_diag_write(" end=0x");
    gc_diag_hex64(end);
    import_diag_write(" n=0x");
    gc_diag_hex64(n_bytes);
    import_diag_write("\n");
}

// A valid mp_code_state_t always lives on the pystack (normal calls, via
// fun_bc_call → mp_pystack_alloc) or on the GC heap (generators, via m_new).
// The recurring agent-GUI crash corrupts the live code_state pointer to a
// .text address on the VM's exception/nlr re-entry path, so the next opcode
// fetch (`*ip` in mp_execute_bytecode) dereferences a wild ip
// (FAR=0x3860692651000408, EC=0x25).  py/vm.c calls this to detect that
// BEFORE the deref and bail with a clean RuntimeError.  Returns 1 if cs points
// into a region where a real code_state can live, 0 otherwise.
int nexusai_code_state_is_valid(const void *cs) {
    unsigned long p = (unsigned long)cs;
    if (p == 0) {
        return 0;
    }
#if MICROPY_ENABLE_PYSTACK
    if (pystack_ptr) {
        unsigned long lo = (unsigned long)pystack_ptr;
        if (p >= lo && p < lo + MICROPY_PYSTACK_SIZE) {
            return 1;
        }
    }
#endif
    if (gc_heap_ptr) {
        unsigned long lo = (unsigned long)gc_heap_ptr;
        if (p >= lo && p < lo + MICROPY_GC_HEAP_SIZE) {
            return 1;
        }
    }
    return 0;
}

// Reports a detected code_state corruption (cs outside pystack and GC heap)
// once over the diag UART before py/vm.c raises the clean RuntimeError.  Prints
// the wild value + both valid windows so the upstream corruptor can be chased.
// Capped to avoid UART flooding.
void nexusai_code_state_corrupt_report(const void *cs) {
    static int reported = 0;
    if (reported >= 8) {
        return;
    }
    reported++;
    import_diag_write("CODE_STATE_CORRUPT cs=0x");
    gc_diag_hex64((unsigned long)cs);
    import_diag_write(" pystack=0x");
    gc_diag_hex64((unsigned long)pystack_ptr);
    import_diag_write(" pyend=0x");
    gc_diag_hex64((unsigned long)pystack_ptr + MICROPY_PYSTACK_SIZE);
    import_diag_write(" gc=0x");
    gc_diag_hex64((unsigned long)gc_heap_ptr);
    import_diag_write(" gcend=0x");
    gc_diag_hex64((unsigned long)gc_heap_ptr + MICROPY_GC_HEAP_SIZE);
    import_diag_write("\n");
}

// A valid bytecode-function object (mp_obj_fun_bc_t) is always GC-heap
// allocated (MP_BC_MAKE_FUNCTION → m_new), so a live code_state->fun_bc must
// be 8-aligned and inside the GC heap.  The recurring GUI crash corrupts the
// fun_bc field (offset 0 of a pystack code_state) to a wild value mid-exec —
// e.g. a boot-stack address 0x04FEA29F — so py/vm.c's exception handler then
// fetches an opcode from fun_bc->bytecode = string garbage (FAR=
// 0x45474449575F4955 "UI_WIDGE", EC=0x25).  vm.c calls this to detect that
// BEFORE the deref.  Returns 1 if p can be a real heap object, 0 otherwise.
int nexusai_heap_obj_is_valid(const void *p) {
    unsigned long v = (unsigned long)p;
    if (v == 0 || (v & 7u) != 0) {
        return 0;
    }
    if (gc_heap_ptr) {
        unsigned long lo = (unsigned long)gc_heap_ptr;
        if (v >= lo && v < lo + MICROPY_GC_HEAP_SIZE) {
            return 1;
        }
    }
    return 0;
}

// Reports a detected fun_bc corruption (code_state->fun_bc not a heap object)
// once over the diag UART before vm.c skips the wild prelude decode.  Prints
// the owning code_state and the wild fun_bc so the corruptor can be chased.
void nexusai_fun_bc_corrupt_report(const void *cs, const void *fun_bc) {
    static int reported = 0;
    if (reported >= 8) {
        return;
    }
    reported++;
    import_diag_write("FUN_BC_CORRUPT cs=0x");
    gc_diag_hex64((unsigned long)cs);
    import_diag_write(" fun_bc=0x");
    gc_diag_hex64((unsigned long)fun_bc);
    import_diag_write(" gc=0x");
    gc_diag_hex64((unsigned long)gc_heap_ptr);
    import_diag_write(" gcend=0x");
    gc_diag_hex64((unsigned long)gc_heap_ptr + MICROPY_GC_HEAP_SIZE);
    import_diag_write("\n");
}

// Called from m_malloc_fail (py/runtime.c) BEFORE the MemoryError is
// raised: prints the exact failed request size and whether the heap was
// locked. With the GC heap nearly empty (66 MB contiguous free), a repeated
// failure here means a corrupt/absurd size — the number identifies the
// call site (e.g. w*h*3 patterns point at frame/image buffers). Capped.
void nexusai_malloc_fail_report(unsigned long bytes, int locked) {
    static int reported_mf = 0;
    if (reported_mf >= 8) {
        return;
    }
    reported_mf++;
    import_diag_write("M_MALLOC_FAIL bytes=0x");
    gc_diag_hex64(bytes);
    import_diag_write(locked ? " locked=1\n" : " locked=0\n");
}

// nlr_top validation bounds (see py/nlr.c): Python runs on core 0, whose
// stack occupies the top 4 MiB of the .boot_stack block — every legitimate
// nlr_buf address lies inside it.
extern char __boot_stack_start[];
extern char __boot_stack_end[];
unsigned long nexusai_nlr_stack_lo(void) {
    return (unsigned long)__boot_stack_start + 8ul * 1024 * 1024;
}
unsigned long nexusai_nlr_stack_hi(void) {
    return (unsigned long)__boot_stack_end;
}
void nexusai_nlr_corrupt_report(unsigned long bad_top) {
    static int reported_nlr = 0;
    if (reported_nlr >= 8) {
        return;
    }
    reported_nlr++;
    import_diag_write("NLR_TOP_CORRUPT top=0x");
    gc_diag_hex64(bad_top);
    import_diag_write("\n");
}

// Shadow ring of (buf, pusher-LR) recorded at nlr_push time (see py/nlr.c):
// by the time a stale buf is detected its frame is reused and the in-buf LR
// is garbage — the ring preserves the true pusher.
static struct {
    const void *buf;
    unsigned long lr;
} nexusai_nlr_ring[64];
static unsigned int nexusai_nlr_ring_i = 0;

void nexusai_nlr_note_push(void *buf, unsigned long pusher_lr) {
    unsigned int i = (nexusai_nlr_ring_i++) & 63u;
    nexusai_nlr_ring[i].buf = buf;
    nexusai_nlr_ring[i].lr = pusher_lr;
}

// Ring of (nlr_buf, attribute name) recorded at mp_load_method_protected
// entry (see runtime.c). When the skew report finds a leaked buf whose pusher
// is mp_load_method_protected, it looks the buf up here to name the exact
// attribute lookup that leaked. The attr string is a qstr pool pointer (stable
// for the process lifetime), so storing the pointer is safe.
static struct {
    const void *buf;
    const char *attr;
} nexusai_prot_ring[64];
static unsigned int nexusai_prot_ring_i = 0;

void nexusai_nlr_note_protected(void *buf, const char *attr) {
    unsigned int i = (nexusai_prot_ring_i++) & 63u;
    nexusai_prot_ring[i].buf = buf;
    nexusai_prot_ring[i].attr = attr;
}

// Most-recent-first lookup of a leaked buf's attribute name, or NULL.
static const char *nexusai_prot_attr_for(const void *buf) {
    for (unsigned int k = 0; k < 64u; k++) {
        unsigned int i = (nexusai_prot_ring_i + 63u - k) & 63u;
        if (nexusai_prot_ring[i].buf == buf) {
            return nexusai_prot_ring[i].attr;
        }
    }
    return 0;
}

// nlr-chain skew healed at a protected scope exit (see runtime.c
// mp_load_method_protected): prints what the chain head was vs what the
// snapshot said it must be. Each line = one inner leak absorbed.
void nexusai_nlr_skew_report(void *got, void *expect) {
    static int reported_skew = 0;
    if (reported_skew >= 8) {
        return;
    }
    reported_skew++;
    import_diag_write("NLR_SKEW got=0x");
    gc_diag_hex64((unsigned long)got);
    import_diag_write(" expect=0x");
    gc_diag_hex64((unsigned long)expect);
    // `got` below `expect` = leaked inner frame(s) still heading the chain.
    // Their stack frames are dead, but the push-time ring still names each
    // pusher — walk got->prev toward expect (bounded, bounds-checked since
    // dead frames may hold garbage prev pointers) and print the push LRs.
    unsigned long lo = nexusai_nlr_stack_lo(), hi = nexusai_nlr_stack_hi();
    const void *p = got;
    for (int hop = 0; hop < 4 && p && p != expect; hop++) {
        unsigned long v = (unsigned long)p;
        if (v < lo || v >= hi || (v & 7u)) {
            break;
        }
        unsigned long ring_lr = 0;
        for (unsigned int k = 0; k < 64u; k++) {
            unsigned int i = (nexusai_nlr_ring_i + 63u - k) & 63u;
            if (nexusai_nlr_ring[i].buf == p) {
                ring_lr = nexusai_nlr_ring[i].lr;
                break;
            }
        }
        import_diag_write(" leak=0x");
        gc_diag_hex64(v);
        import_diag_write("/lr=0x");
        gc_diag_hex64(ring_lr);
        {
            const char *attr = nexusai_prot_attr_for(p);
            if (attr) {
                import_diag_write("/attr=");
                import_diag_write(attr);
            }
        }
        p = *(const void *const *)p; // nlr_buf_t.prev is field 0
    }
    import_diag_write("\n");
}

// A push was leaked (function returned without nlr_pop): prints the stale
// buf address, the (likely reused) in-buf LR, and the TRUE pusher LR from
// the push-time ring (symbolize offline — this names the leaking function).
void nexusai_nlr_stale_report(unsigned long stale_top, unsigned long pusher_lr) {
    static int reported_stale = 0;
    if (reported_stale >= 8) {
        return;
    }
    reported_stale++;
    unsigned long ring_lr = 0;
    // Most-recent-first scan for the stale buf's push record.
    for (unsigned int k = 0; k < 64u; k++) {
        unsigned int i = (nexusai_nlr_ring_i + 63u - k) & 63u;
        if ((unsigned long)nexusai_nlr_ring[i].buf == stale_top) {
            ring_lr = nexusai_nlr_ring[i].lr;
            break;
        }
    }
    import_diag_write("NLR_STALE top=0x");
    gc_diag_hex64(stale_top);
    import_diag_write(" inbuf_lr=0x");
    gc_diag_hex64(pusher_lr);
    import_diag_write(" push_lr=0x");
    gc_diag_hex64(ring_lr);
    import_diag_write("\n");
}

// Same as above but also names the in-flight exception type + message (a
// MemoryError message carries the failed allocation size), and dumps GC
// heap occupancy — together these identify the repeated raiser and whether
// the heap is genuinely exhausted. Capped; the gc_info() full-table walk
// (~18 ms) is acceptable at this frequency.
void nexusai_fun_bc_corrupt_report3(const void *cs, const void *fun_bc,
                                    const char *exc_name, const char *exc_msg) {
    static int reported2 = 0;
    if (reported2 >= 8) {
        return;
    }
    reported2++;
    import_diag_write("FUN_BC_CORRUPT exc=");
    import_diag_write(exc_name ? exc_name : "?");
    import_diag_write(" msg=");
    import_diag_write((exc_msg && exc_msg[0]) ? exc_msg : "-");
    {
        gc_info_t info;
        gc_info(&info);
        import_diag_write(" gc_used=0x");
        gc_diag_hex64((unsigned long)info.used);
        import_diag_write(" gc_free=0x");
        gc_diag_hex64((unsigned long)info.free);
        import_diag_write(" max_free_blk=0x");
        gc_diag_hex64((unsigned long)info.max_free);
    }
    import_diag_write(" ");
    nexusai_fun_bc_corrupt_report(cs, fun_bc);
    import_diag_write("\n");
}

// Reports a code_state whose value-stack pointer (sp) has escaped its frame's
// state[] array — the residual GUI crash (a generator/genexpr whose sp is a wild
// value, faulting the VM on the next PUSH).  Prints sp + the valid [lo,hi) window
// so the magnitude/direction of the escape is visible.  Capped.
void nexusai_code_state_sp_report(const void *cs, const void *sp,
                                  const void *lo, const void *hi) {
    static int reported = 0;
    if (reported >= 8) {
        return;
    }
    reported++;
    import_diag_write("CODE_STATE_SP_BAD cs=0x");
    gc_diag_hex64((unsigned long)cs);
    import_diag_write(" sp=0x");
    gc_diag_hex64((unsigned long)sp);
    import_diag_write(" lo=0x");
    gc_diag_hex64((unsigned long)lo);
    import_diag_write(" hi=0x");
    gc_diag_hex64((unsigned long)hi);
    import_diag_write("\n");
}

// Verify both guard bands.  Returns 0 if intact, 1 if any clobber was found.
// `where` labels the checkpoint.  Reports are capped to avoid log spam.
int nexusai_gc_canary_check(const char *where) {
    if (!gc_guard_lo || !gc_guard_hi) {
        return 0;
    }
    for (int g = 0; g < 2; g++) {
        unsigned char *band = (g == 0) ? gc_guard_lo : gc_guard_hi;
        unsigned long *w = (unsigned long *)band;
        unsigned long n = NEXUSAI_GC_GUARD_BYTES / sizeof(unsigned long);
        for (unsigned long i = 0; i < n; i++) {
            if (w[i] == gc_canary_word(i)) {
                continue;
            }
            if (gc_canary_reports < 64) {
                gc_canary_reports++;
                import_diag_write("!!! GC_CANARY clobber where=");
                import_diag_write(where ? where : "?");
                import_diag_write(g == 0 ? " band=LO slot=" : " band=HI slot=");
                import_diag_write_u32((unsigned int)i);
                import_diag_write(" at=0x");
                gc_diag_hex64((unsigned long)&w[i]);
                import_diag_write(" got=0x");
                gc_diag_hex64(w[i]);
                import_diag_write(" ctx=");
                for (long k = -1; k <= 6; k++) {
                    long idx = (long)i + k;
                    if (idx < 0 || (unsigned long)idx >= n) {
                        continue;
                    }
                    gc_diag_hex64(w[(unsigned long)idx]);
                    import_diag_write(" ");
                }
                import_diag_write("\n");
            }
            return 1;
        }
    }
    return 0;
}

// Set to 1 once nexusai_micropython_init() has run gc_init()+mp_init().
// Defined here (ahead of nexusai_gc_info) so the GC-stats shim can guard on it.
static int mp_initialized = 0;

// Returns the MicroPython GC stats used by the Memory Agent.
// Uses a full gc_info_t so the field layout always matches the real struct.
// MUST guard on mp_initialized: gc_info() before gc_init() walks uninitialised
// GC state and faults (e.g. `memory-agent status` run before any Python use →
// sync external abort at a low MMIO address). Return zeros until the GC exists.
void nexusai_gc_info(unsigned long *total, unsigned long *used,
                     unsigned long *freed, unsigned long *max_free) {
    if (!mp_initialized) {
        if (total)    *total    = 0;
        if (used)     *used     = 0;
        if (freed)    *freed    = 0;
        if (max_free) *max_free = 0;
        return;
    }
    gc_info_t info;
    gc_info(&info);
    if (total)    *total    = (unsigned long)info.total;
    if (used)     *used     = (unsigned long)info.used;
    if (freed)    *freed    = (unsigned long)info.free;
    if (max_free) *max_free = (unsigned long)info.max_free;
}

static const char *path_basename(const char *path) {
    if (!path) return NULL;
    const char *base = path;
    for (const char *p = path; *p; ++p) {
        if (*p == '/') {
            base = p + 1;
        }
    }
    return base;
}

static bool base_equals_name_or_py(const char *base, const char *name) {
    if (!base || !name) return false;
    size_t i = 0;
    while (name[i] && base[i] == name[i]) {
        ++i;
    }
    if (name[i] != '\0') {
        return false;
    }
    if (base[i] == '\0') {
        return true;
    }
    return base[i] == '.' && base[i + 1] == 'p' && base[i + 2] == 'y' && base[i + 3] == '\0';
}

static bool path_is_gui_bootstrap_module(const char *path) {
    const char *base = path_basename(path);
    return base_equals_name_or_py(base, "gui")
        || base_equals_name_or_py(base, "gui_demo")
        || base_equals_name_or_py(base, "gui_illustration");
}

static bool fs_join_import_path(const char *root, const char *path, char *out, size_t out_len) {
    if (path[0] == '/') {
        size_t path_len = strlen(path);
        if (path_len + 1 > out_len) {
            return false;
        }
        memcpy(out, path, path_len + 1);
        return true;
    }

    size_t root_len = strlen(root);
    size_t path_len = strlen(path);
    size_t total_len = root_len + 1 + path_len + 1;
    if (total_len > out_len) {
        return false;
    }

    size_t offset = 0;
    if (root_len > 0) {
        memcpy(out, root, root_len);
        offset += root_len;
    }
    out[offset++] = '/';
    memcpy(out + offset, path, path_len);
    out[offset + path_len] = '\0';
    return true;
}

// A signed app under its own identity (2026-12-24, src/kernel/app_identity.rs):
// the folder it imports from (0 = the common rules hold), and the check of the
// bytes just read against the signed list.
extern unsigned int nexusai_app_import_root(unsigned char *out, unsigned int out_len);
extern int nexusai_app_import_allowed(const unsigned char *path, unsigned int path_len,
    const unsigned char *data, unsigned int data_len);

// `root` receives the app's folder.
static bool app_own_root(char *root, size_t root_len) {
    unsigned int n = nexusai_app_import_root((unsigned char *)root, (unsigned int)(root_len - 1));
    root[n] = '\0';
    return n != 0;
}

static bool app_is_own(void) {
    char root[64];
    return app_own_root(root, sizeof(root));
}

static bool fs_resolve_import_path(const char *path, char *resolved, size_t resolved_len,
    bool *is_dir_out, unsigned int *size_out) {
    const char *roots[] = { "", "/packages", "/lib" };

    char own[64];
    if (app_own_root(own, sizeof(own))) {
        // Its own folder and nothing else, whatever `sys.path` says.
        size_t n = strlen(own);
        if (path[0] == '/' && (strncmp(path, own, n) != 0 || path[n] != '/')) {
            return false;
        }
        return fs_join_import_path(own, path, resolved, resolved_len)
            && nexusai_fs_stat((const unsigned char *)resolved, (unsigned int)strlen(resolved), is_dir_out, size_out) == 0;
    }

    if (path[0] == '/') {
        if (!fs_join_import_path("", path, resolved, resolved_len)) {
            return false;
        }
        return nexusai_fs_stat((const unsigned char *)resolved, (unsigned int)strlen(resolved), is_dir_out, size_out) == 0;
    }

    for (size_t i = 0; i < sizeof(roots) / sizeof(roots[0]); ++i) {
        if (!fs_join_import_path(roots[i], path, resolved, resolved_len)) {
            continue;
        }
        if (nexusai_fs_stat((const unsigned char *)resolved, (unsigned int)strlen(resolved), is_dir_out, size_out) == 0) {
            return true;
        }
    }

    return false;
}

// ─── Embedded (virtual) module table ─────────────────────────────────────────
//
// ONE table for both halves of an import: MicroPython asks mp_import_stat()
// whether a module exists and only then calls mp_lexer_new_from_file().  Until
// 2026-11-03 each half carried its own strcmp chain and they drifted:
// `nexusdoc` and `agent_os` were in the lexer chain only, so `import nexusdoc`
// (which the REPL banner advertises) died with "ImportError: module not found"
// before the lexer was ever reached.  Add a module here AND to gen_headers.py.
typedef struct {
    const char *name;
    const char *src;
    unsigned int len;
    bool fs_first; // an app's own file of the same name wins
} vmod_entry_t;

#define VMOD(n, s) { n, s, (unsigned int)(sizeof(s) - 1), false }
// Names an existing app may already use for a file of its own (2026-12-22).
#define VMOD_FS_FIRST(n, s) { n, s, (unsigned int)(sizeof(s) - 1), true }
static const vmod_entry_t VMODS[] = {
    VMOD("gui",                    gui_src),
    VMOD("gui_demo",               gui_demo_src),
    VMOD("gui_illustration",       gui_illustration_src),
    VMOD("numpy",                  numpy_src),
    VMOD("pandas",                 pandas_src),
    VMOD("scipy",                  scipy_src),
    // 2026-12-13: gen_headers.py has generated sklearn_src.h since the module
    // was written, but it was never included or listed here, so `import
    // sklearn` died on the device with "ImportError: module not found" while
    // every host test (which reads micropython_port/ from disk) passed.
    VMOD("sklearn",                sklearn_src),
    // Same date, same gap: documented in docs/python_api/skimage.md, tested on
    // the host, never embedded.
    VMOD("skimage",                skimage_src),
    VMOD("lxml",                   lxml_src),
    VMOD("shapely",                shapely_src),
    VMOD("tokenizers",             tokenizers_src),
    VMOD("langchain",              langchain_src),
    VMOD("botocore",               botocore_src),
    VMOD("grpc",                   grpc_src),
    VMOD("ui",                     ui_src),
    VMOD("barcode",                barcode_src),
    VMOD("audio",                  audio_src),
    VMOD("voice",                  voice_src),
    VMOD("machine",                machine_src),
    VMOD("elevenlabs",             elevenlabs_src),
    VMOD("kubernetes",             kubernetes_src),
    VMOD("socket",                 socket_src),
    VMOD("server",                 server_src),
    VMOD("requests",               requests_src),
    VMOD("asyncio",                asyncio_src),
    VMOD("camera",                 camera_src),
    VMOD("display",                display_src),
    VMOD("cv2",                    cv2_src),
    VMOD("os",                     os_src),
    VMOD("time",                   time_src),
    VMOD("utime",                  utime_src),
    VMOD("nn",                     nn_src),
    VMOD("pip",                    pip_src),
    VMOD("wlan",                   wlan_src),
    VMOD("cloud",                  cloud_src),
    VMOD("fhir",                   fhir_py_src),
    VMOD("hl7",                    hl7_py_src),
    VMOD("mllp",                   mllp_py_src),
    VMOD("medchan",                medchan_py_src),
    VMOD("records",                records_py_src),
    VMOD("results",                results_py_src),
    VMOD_FS_FIRST("app",           app_py_src),
    VMOD("_appmains",              appmains_py_src),
    VMOD("bluetooth",              bluetooth_py_src),
    VMOD("ieee11073",              ieee11073_py_src),
    VMOD("dicom",                  dicom_py_src),
    // 2026-12-12: documented since the module was written, never importable.
    VMOD("medimage",               medimage_py_src),
    VMOD("smart_auth",             smart_auth_py_src),
    VMOD("demo_medical_protocols", demo_medical_protocols_src),
    VMOD("gui_video_player",       gui_video_player_src),
    VMOD("text_echo",              text_echo_src),
    VMOD("text_save",              text_save_src),
    VMOD("demo_gui_customization", demo_gui_customization_src),
    VMOD("demo_video_interactive", demo_video_interactive_src),
    VMOD("demo_native_rag",        demo_native_rag_src),
    VMOD("gl",                     gl_src),
    VMOD("agent_os",               agent_os_src),
    VMOD("nexusdoc",               nexusdoc_src),
    VMOD_FS_FIRST("hashlib",    hashlib_src),
    VMOD_FS_FIRST("base64",     base64_src),
    VMOD_FS_FIRST("audit",      audit_src),
    VMOD_FS_FIRST("webhook",    webhook_src),
    VMOD_FS_FIRST("pdf",        pdf_src),
    VMOD_FS_FIRST("doc",        doc_src),
    VMOD_FS_FIRST("sso",        sso_src),
    VMOD("_mathx",                 _mathx_src),
    VMOD("_randomx",               _randomx_src),
    VMOD("_collectionsx",          _collectionsx_src),
};
#undef VMOD
#undef VMOD_FS_FIRST

static const vmod_entry_t *vmod_lookup(const char *base) {
    for (size_t i = 0; i < sizeof(VMODS) / sizeof(VMODS[0]); i++) {
        if (strcmp(base, VMODS[i].name) == 0) return &VMODS[i];
    }
    return NULL;
}

// The embedded module for `base`, or NULL when `path` is an operator's own
// file that goes first.  Both halves of an import ask here.
static const vmod_entry_t *vmod_select(const char *base, const char *path) {
    const vmod_entry_t *vm = vmod_lookup(base);
    if (vm == NULL || !vm->fs_first) return vm;
    // A signed app gets the OS module: its rights are used through it.
    // `app` (2026-12-25) gives no rights and is a name apps signed before it
    // use for a file of their own: that file goes first there too.
    if (app_is_own() && strcmp(base, "app") != 0) return vm;
    char file[256], resolved[256];
    size_t n = strlen(path);
    bool has_ext = n > 3 && strcmp(path + n - 3, ".py") == 0;
    if (n + 4 > sizeof(file)) return vm;
    memcpy(file, path, n);
    memcpy(file + n, has_ext ? "" : ".py", has_ext ? 1 : 4);
    bool is_dir = false;
    unsigned int size = 0;
    if (fs_resolve_import_path(file, resolved, sizeof(resolved), &is_dir, &size) && !is_dir) {
        return NULL;
    }
    return vm;
}

// A module built into the interpreter that a file of the same name would
// replace (`json`, `random`, ...): the import system asks the file system
// first.  By name, without starting the module.
static bool is_builtin_module(const char *name) {
    qstr q = qstr_find_strn(name, strlen(name));
    return q != MP_QSTRnull
        && (mp_map_lookup((mp_map_t *)&mp_builtin_module_map, MP_OBJ_NEW_QSTR(q), MP_MAP_LOOKUP) != NULL
            || mp_map_lookup((mp_map_t *)&mp_builtin_extensible_module_map, MP_OBJ_NEW_QSTR(q), MP_MAP_LOOKUP) != NULL);
}

// Called by MicroPython's import system to check if a module exists.
mp_import_stat_t mp_import_stat(const char *path) {
    import_diag_emit("stat", path);
    if (path_is_gui_bootstrap_module(path)) {
        return MP_IMPORT_STAT_FILE;
    }
    char _name_buf[64];
    const char *base = vmod_name_r(path, _name_buf, sizeof(_name_buf));
    if (!base) return MP_IMPORT_STAT_NO_EXIST;
    // Embedded modules (VMODS; the GUI bootstrap trio sits first so widget
    // startup walks the fewest strcmp calls), then the filesystem.
    if (vmod_select(base, path)) return MP_IMPORT_STAT_FILE;
    // A signed app's own file never stands in for an OS module.  "Not here"
    // makes the import system take the built-in one.  By the last part of the
    // name, like the embedded modules above, so `pkg/json.py` is out too: this
    // side cannot tell a package from a folder the app put into `sys.path`.
    if (app_is_own() && is_builtin_module(base)) return MP_IMPORT_STAT_NO_EXIST;

    char resolved[256];
    bool is_dir = false;
    unsigned int size = 0;
    if (fs_resolve_import_path(path, resolved, sizeof(resolved), &is_dir, &size)) {
        return is_dir ? MP_IMPORT_STAT_DIR : MP_IMPORT_STAT_FILE;
    }

    return MP_IMPORT_STAT_NO_EXIST;
}

// Called when the import system wants to load the file.
mp_lexer_t *mp_lexer_new_from_file(qstr filename) {
    const char *filename_str = qstr_str(filename);
    import_diag_emit("lexer", filename_str);
    nexusai_gc_canary_check(filename_str); // checkpoint: GC heap intact entering this module load?
    // Breadcrumb: tag the hard-fault recorder so a fault during lexing is labelled
    // activity=2 (ACTIVITY_MP_LEXER).  We set it at entry and do NOT explicitly
    // clear it on each return path — the breadcrumb reflects "last entered lexer",
    // which is exactly the right label for a fault that fires mid-lexing.  The next
    // activity transition (parse/exec) will overwrite it via nexusai_memagent_set_activity.
    nexusai_memagent_set_activity(2); /* ACTIVITY_MP_LEXER */
    if (path_is_gui_bootstrap_module(filename_str)) {
        const char *base = path_basename(filename_str);
        if (base_equals_name_or_py(base, "gui")) {
            return mp_lexer_new_from_str_len(filename, gui_src, gui_src_len, 0);
        }
        if (base_equals_name_or_py(base, "gui_demo")) {
            return mp_lexer_new_from_str_len(filename, gui_demo_src, gui_demo_src_len, 0);
        }
        return mp_lexer_new_from_str_len(filename, gui_illustration_src, gui_illustration_src_len, 0);
    }
    char _name_buf[64];
    const char *base = vmod_name_r(filename_str, _name_buf, sizeof(_name_buf));
    if (!base) return mp_lexer_new_from_str_len(filename, "", 0, 0);
    const vmod_entry_t *vm = vmod_select(base, filename_str);
    if (vm) return mp_lexer_new_from_str_len(filename, vm->src, vm->len, 0);

    char resolved[256];
    bool is_dir = false;
    unsigned int size = 0;
    if (fs_resolve_import_path(qstr_str(filename), resolved, sizeof(resolved), &is_dir, &size) && !is_dir) {
        size_t alloc_len = size == 0 ? 1 : size;
        char *buf = m_new(char, alloc_len);
        unsigned int bytes_read = 0;
        int rc = nexusai_fs_read_file((const unsigned char *)resolved, (unsigned int)strlen(resolved),
            (unsigned char *)buf, (unsigned int)alloc_len, &bytes_read);
        if (rc != 0) {
            m_del(char, buf, alloc_len);
            mp_raise_OSError(MP_ENOENT);
        }
        // The bytes in hand, not the file: it may change in between.  `execfile`
        // comes through here as well.
        if (!nexusai_app_import_allowed((const unsigned char *)resolved, (unsigned int)strlen(resolved),
                (const unsigned char *)buf, bytes_read)) {
            m_del(char, buf, alloc_len);
            mp_raise_msg_varg(&mp_type_ImportError, MP_ERROR_TEXT("%s is not the file that was signed"), filename_str);
        }
        return mp_lexer_new_from_str_len(filename, buf, bytes_read, alloc_len);
    }

    mp_raise_OSError(MP_ENOENT);
}

// Called by the NLR system when a jump fails fatally (no matching handler).
__attribute__((noreturn)) void nlr_jump_fail(void *val) {
    nexusai_fatal(1u, (unsigned long long)(uintptr_t)val);
}

// ─── Native 'onnx' module ────────────────────────────────────────────────────
//
// Provides onnx.run(path, input) and onnx.inspect(path) callable from any
// Python script running inside the kernel.  Both functions delegate to Rust
// via the FFI callbacks exported from src/kernel/python.rs.

extern int nexusai_onnx_run_model(
    const unsigned char *path,  unsigned int path_len,
    const unsigned char *input, unsigned int input_len,
    unsigned char *out_backend,
    unsigned int  *out_output_len);

extern int nexusai_onnx_inspect_model(
    const unsigned char *path, unsigned int path_len,
    unsigned int *out_total_ops,
    unsigned int *out_npu_ops);

extern int nexusai_onnx_run_model_verbose(
    const unsigned char *path,  unsigned int path_len,
    const unsigned char *input, unsigned int input_len,
    unsigned char *out_backend,
    unsigned int  *out_output_len,
    unsigned int  *out_npu_job_id,
    unsigned int  *out_npu_ops,
    unsigned int  *out_cpu_ops);

extern void nexusai_onnx_npu_stats(
    unsigned int *out_queue_depth,
    unsigned int *out_queue_drops,
    unsigned int *out_inflight_job);

extern unsigned int nexusai_npu_precision_caps(void);

extern int nexusai_npu_set_precision(
    unsigned int input_dtype,
    unsigned int weight_dtype,
    unsigned int output_dtype);

extern void nexusai_npu_get_precision(
    unsigned int *out_input,
    unsigned int *out_weight,
    unsigned int *out_output);

extern unsigned int nexusai_onnx_backend_name(
    unsigned char *buf,
    unsigned int   buf_len);

extern int  nexusai_onnx_load_model(
    const unsigned char *path, unsigned int path_len);
extern int  nexusai_onnx_close_model(unsigned int handle);
extern unsigned int nexusai_onnx_clear_all(void);
extern int  nexusai_onnx_run_handle(
    unsigned int handle,
    const unsigned char *input, unsigned int input_len,
    unsigned char *out_backend,
    unsigned int  *out_output_len);

/* Refuse a native that reaches the language model, the speech models, the
 * NPU or the console from inside the tick of a long voice / model call
 * (2026-12-14, security review of the asyncio work).  The tick's Python
 * code runs while the kernel is in the middle of an answer and holds the
 * engine state; a second way into that state from here would alias it.
 * `audio_call_begin` refuses the three long calls; this refuses the rest.
 * A NEW native that reaches llm_engine / stt / tts / the NPU or runs a
 * console command MUST call it. */
static int audio_tick_depth;
static void audio_tick_refuse(void) {
    if (audio_tick_depth > 0) {
        mp_raise_msg(&mp_type_RuntimeError,
                     MP_ERROR_TEXT("busy - not available while a model or voice call is running"));
    }
}

// onnx.run(path: str, input: bytes) -> dict {"backend": int, "output_len": int}
static mp_obj_t onnx_run(mp_obj_t path_obj, mp_obj_t input_obj) {
    audio_tick_refuse();
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);

    mp_buffer_info_t bufinfo;
    mp_get_buffer_raise(input_obj, &bufinfo, MP_BUFFER_READ);

    unsigned char backend    = 0xFF;
    unsigned int  output_len = 0;
    int rc = nexusai_onnx_run_model(
        (const unsigned char *)path,        (unsigned int)path_len,
        (const unsigned char *)bufinfo.buf, (unsigned int)bufinfo.len,
        &backend, &output_len);

    if (rc != 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("onnx: run failed"));
    }

    mp_obj_t dict = mp_obj_new_dict(2);
    mp_obj_dict_store(dict,
        MP_OBJ_NEW_QSTR(MP_QSTR_backend),    mp_obj_new_int(backend));
    mp_obj_dict_store(dict,
        MP_OBJ_NEW_QSTR(MP_QSTR_output_len), mp_obj_new_int(output_len));
    return dict;
}
MP_DEFINE_CONST_FUN_OBJ_2(onnx_run_obj, onnx_run);

// onnx.inspect(path: str) -> dict {"total_ops": int, "npu_ops": int}
static mp_obj_t onnx_inspect(mp_obj_t path_obj) {
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);

    unsigned int total_ops = 0, npu_ops = 0;
    int rc = nexusai_onnx_inspect_model(
        (const unsigned char *)path, (unsigned int)path_len,
        &total_ops, &npu_ops);

    if (rc != 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("onnx: inspect failed"));
    }

    mp_obj_t dict = mp_obj_new_dict(2);
    mp_obj_dict_store(dict,
        MP_OBJ_NEW_QSTR(MP_QSTR_total_ops), mp_obj_new_int(total_ops));
    mp_obj_dict_store(dict,
        MP_OBJ_NEW_QSTR(MP_QSTR_npu_ops),   mp_obj_new_int(npu_ops));
    return dict;
}
MP_DEFINE_CONST_FUN_OBJ_1(onnx_inspect_obj, onnx_inspect);

// onnx.run_verbose(path: str, input: bytes) ->
//   dict {"backend": int, "output_len": int, "npu_job_id": int,
//         "npu_ops": int, "cpu_ops": int}
static mp_obj_t onnx_run_verbose(mp_obj_t path_obj, mp_obj_t input_obj) {
    audio_tick_refuse();
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);

    mp_buffer_info_t bufinfo;
    mp_get_buffer_raise(input_obj, &bufinfo, MP_BUFFER_READ);

    unsigned char backend     = 0xFF;
    unsigned int  output_len  = 0;
    unsigned int  npu_job_id  = 0;
    unsigned int  npu_ops     = 0;
    unsigned int  cpu_ops     = 0;

    int rc = nexusai_onnx_run_model_verbose(
        (const unsigned char *)path,        (unsigned int)path_len,
        (const unsigned char *)bufinfo.buf, (unsigned int)bufinfo.len,
        &backend, &output_len, &npu_job_id, &npu_ops, &cpu_ops);

    if (rc != 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("onnx: run_verbose failed"));
    }

    mp_obj_t dict = mp_obj_new_dict(5);
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_backend),    mp_obj_new_int(backend));
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_output_len), mp_obj_new_int(output_len));
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_npu_job_id), mp_obj_new_int(npu_job_id));
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_npu_ops),    mp_obj_new_int(npu_ops));
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_cpu_ops),    mp_obj_new_int(cpu_ops));
    return dict;
}
MP_DEFINE_CONST_FUN_OBJ_2(onnx_run_verbose_obj, onnx_run_verbose);

// onnx.npu_stats() -> dict {"queue_depth": int, "queue_drops": int, "inflight_job_id": int}
static mp_obj_t onnx_npu_stats(void) {
    unsigned int queue_depth = 0, queue_drops = 0, inflight_job = 0;
    nexusai_onnx_npu_stats(&queue_depth, &queue_drops, &inflight_job);

    mp_obj_t dict = mp_obj_new_dict(3);
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_queue_depth),    mp_obj_new_int(queue_depth));
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_queue_drops),    mp_obj_new_int(queue_drops));
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_inflight_job_id),mp_obj_new_int(inflight_job));
    return dict;
}
MP_DEFINE_CONST_FUN_OBJ_0(onnx_npu_stats_obj, onnx_npu_stats);

// onnx.precision_caps() -> dict {"int4": bool, "int8": bool, "int16": bool, "fp16": bool}
static mp_obj_t onnx_precision_caps(void) {
    unsigned int caps = nexusai_npu_precision_caps();
    mp_obj_t dict = mp_obj_new_dict(4);
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_int4),
        (caps & (1 << 0)) ? mp_const_true : mp_const_false);
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_int8),
        (caps & (1 << 1)) ? mp_const_true : mp_const_false);
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_int16),
        (caps & (1 << 2)) ? mp_const_true : mp_const_false);
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_fp16),
        (caps & (1 << 3)) ? mp_const_true : mp_const_false);
    return dict;
}
MP_DEFINE_CONST_FUN_OBJ_0(onnx_precision_caps_obj, onnx_precision_caps);

// onnx.set_precision(input_dtype: int, weight_dtype: int, output_dtype: int) -> None
//   dtype codes: 0=INT4, 1=INT8, 2=INT16, 3=FP16
static mp_obj_t onnx_set_precision(mp_obj_t input_obj, mp_obj_t weight_obj, mp_obj_t output_obj) {
    audio_tick_refuse();
    unsigned int input_dt  = (unsigned int)mp_obj_get_int(input_obj);
    unsigned int weight_dt = (unsigned int)mp_obj_get_int(weight_obj);
    unsigned int output_dt = (unsigned int)mp_obj_get_int(output_obj);
    int rc = nexusai_npu_set_precision(input_dt, weight_dt, output_dt);
    if (rc != 0) {
        mp_raise_msg(&mp_type_ValueError, MP_ERROR_TEXT("invalid dtype code (0=INT4 1=INT8 2=INT16 3=FP16)"));
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_3(onnx_set_precision_obj, onnx_set_precision);

// onnx.get_precision() -> dict {"input": int, "weight": int, "output": int}
static mp_obj_t onnx_get_precision(void) {
    unsigned int input_dt = 0, weight_dt = 0, output_dt = 0;
    nexusai_npu_get_precision(&input_dt, &weight_dt, &output_dt);
    mp_obj_t dict = mp_obj_new_dict(3);
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_input),  mp_obj_new_int(input_dt));
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_weight), mp_obj_new_int(weight_dt));
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_output), mp_obj_new_int(output_dt));
    return dict;
}
MP_DEFINE_CONST_FUN_OBJ_0(onnx_get_precision_obj, onnx_get_precision);

// onnx.backend_name() -> str  e.g. "rk3588-mmio", "stub-cpu"
static mp_obj_t onnx_backend_name(void) {
    unsigned char buf[32];
    unsigned int  len = nexusai_onnx_backend_name(buf, sizeof(buf));
    return mp_obj_new_str((const char *)buf, len);
}
MP_DEFINE_CONST_FUN_OBJ_0(onnx_backend_name_obj, onnx_backend_name);

// onnx.load(path: str) -> int  (handle 0-3, or RuntimeError)
static mp_obj_t onnx_load(mp_obj_t path_obj) {
    audio_tick_refuse();
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);
    int handle = nexusai_onnx_load_model(
        (const unsigned char *)path, (unsigned int)path_len);
    if (handle < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("onnx: load failed"));
    }
    return mp_obj_new_int(handle);
}
MP_DEFINE_CONST_FUN_OBJ_1(onnx_load_obj, onnx_load);

// onnx.close([handle: int]) -> None
// With no handle, closes all loaded model slots.
static mp_obj_t onnx_close(size_t n_args, const mp_obj_t *args) {
    audio_tick_refuse();
    if (n_args == 0) {
        nexusai_onnx_clear_all();
        return mp_const_none;
    }

    unsigned int handle = (unsigned int)mp_obj_get_int(args[0]);
    int rc = nexusai_onnx_close_model(handle);
    if (rc != 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("onnx: close: invalid handle"));
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(onnx_close_obj, 0, 1, onnx_close);

// onnx.clear() -> int  (number of slots freed)
static mp_obj_t onnx_clear(void) {
    audio_tick_refuse();
    unsigned int freed = nexusai_onnx_clear_all();
    return mp_obj_new_int(freed);
}
MP_DEFINE_CONST_FUN_OBJ_0(onnx_clear_obj, onnx_clear);

// onnx.run_handle(handle: int, input: bytes) -> dict {"backend": int, "output_len": int}
static mp_obj_t onnx_run_handle(mp_obj_t handle_obj, mp_obj_t input_obj) {
    audio_tick_refuse();
    unsigned int handle = (unsigned int)mp_obj_get_int(handle_obj);

    mp_buffer_info_t bufinfo;
    mp_get_buffer_raise(input_obj, &bufinfo, MP_BUFFER_READ);

    unsigned char backend    = 0xFF;
    unsigned int  output_len = 0;
    int rc = nexusai_onnx_run_handle(
        handle,
        (const unsigned char *)bufinfo.buf, (unsigned int)bufinfo.len,
        &backend, &output_len);

    if (rc != 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("onnx: run_handle failed"));
    }

    mp_obj_t dict = mp_obj_new_dict(2);
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_backend),    mp_obj_new_int(backend));
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_output_len), mp_obj_new_int(output_len));
    return dict;
}
MP_DEFINE_CONST_FUN_OBJ_2(onnx_run_handle_obj, onnx_run_handle);

static const mp_rom_map_elem_t onnx_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),      MP_ROM_QSTR(MP_QSTR_onnx) },
    { MP_ROM_QSTR(MP_QSTR_run),           MP_ROM_PTR(&onnx_run_obj) },
    { MP_ROM_QSTR(MP_QSTR_inspect),       MP_ROM_PTR(&onnx_inspect_obj) },
    { MP_ROM_QSTR(MP_QSTR_run_verbose),   MP_ROM_PTR(&onnx_run_verbose_obj) },
    { MP_ROM_QSTR(MP_QSTR_npu_stats),       MP_ROM_PTR(&onnx_npu_stats_obj) },
    { MP_ROM_QSTR(MP_QSTR_precision_caps), MP_ROM_PTR(&onnx_precision_caps_obj) },
    { MP_ROM_QSTR(MP_QSTR_set_precision),  MP_ROM_PTR(&onnx_set_precision_obj) },
    { MP_ROM_QSTR(MP_QSTR_get_precision),  MP_ROM_PTR(&onnx_get_precision_obj) },
    { MP_ROM_QSTR(MP_QSTR_backend_name),   MP_ROM_PTR(&onnx_backend_name_obj) },
    { MP_ROM_QSTR(MP_QSTR_load),          MP_ROM_PTR(&onnx_load_obj) },
    { MP_ROM_QSTR(MP_QSTR_close),         MP_ROM_PTR(&onnx_close_obj) },
    { MP_ROM_QSTR(MP_QSTR_clear),         MP_ROM_PTR(&onnx_clear_obj) },
    { MP_ROM_QSTR(MP_QSTR_run_handle),    MP_ROM_PTR(&onnx_run_handle_obj) },
};
MP_DEFINE_CONST_DICT(onnx_module_globals, onnx_module_globals_table);

const mp_obj_module_t mp_module_onnx = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&onnx_module_globals,
};

// ─── Public API ──────────────────────────────────────────────────────────────

// Register the onnx module with MicroPython's module registry.
// MP_REGISTER_MODULE is intentionally an empty macro at compile time;
// the build system's makeqstrdefs.py scans for it in the preprocessed output
// (compiled with -DNO_QSTR) and generates the moduledefs.h entry that wires
// mp_module_onnx into MICROPY_REGISTERED_MODULES / mp_builtin_module_table.
MP_REGISTER_MODULE(MP_QSTR_onnx, mp_module_onnx);

// ─── Native 'nxgraph' module ──────────────────────────────────────────────
//
// NXGraph v1 flat-format models (tools/onnx_to_nxgraph.py) with NPU matvec
// dispatch — the Python-facing twin of the console's `ai nxgraph run`.
// Unlike the 16 KiB-capped 'onnx' module above, this path carries real-size
// CNN/ViT/MLP models (the arena budget lives in src/kernel/nxgraph.rs).
//
// Typical Python usage:
//   import nxgraph
//   info = nxgraph.probe("/models/resnet18.nxgraph")
//   # info = {"input_len": int, "output_len": int,   (f32 element counts)
//   #         "ops": int, "weights": int}
//   out = bytearray(info["output_len"] * 4)
//   res = nxgraph.run("/models/resnet18.nxgraph", input_bytes, out)
//   # res = {"output_len": int (bytes), "npu_matvecs": int, "cpu_matvecs": int}

extern int nexusai_nxgraph_probe(
    const unsigned char *path, unsigned int path_len,
    unsigned int *out_input_numel,
    unsigned int *out_output_numel,
    unsigned int *out_ops,
    unsigned int *out_weights);

extern int nexusai_nxgraph_run(
    const unsigned char *path,  unsigned int path_len,
    const unsigned char *input, unsigned int input_len,
    unsigned char *out,         unsigned int out_cap,
    unsigned int *out_output_len,
    unsigned int *out_npu_matvecs,
    unsigned int *out_cpu_matvecs);

// nxgraph.probe(path: str) -> dict {input_len, output_len, ops, weights}
static mp_obj_t nxgraph_probe(mp_obj_t path_obj) {
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);

    unsigned int input_numel = 0, output_numel = 0, ops = 0, weights = 0;
    int rc = nexusai_nxgraph_probe(
        (const unsigned char *)path, (unsigned int)path_len,
        &input_numel, &output_numel, &ops, &weights);
    if (rc != 0) {
        mp_raise_msg(&mp_type_RuntimeError,
            MP_ERROR_TEXT("nxgraph: probe failed (not an NXG1 v1 model?)"));
    }

    mp_obj_t dict = mp_obj_new_dict(4);
    mp_obj_dict_store(dict,
        MP_OBJ_NEW_QSTR(MP_QSTR_input_len),  mp_obj_new_int_from_uint(input_numel));
    mp_obj_dict_store(dict,
        MP_OBJ_NEW_QSTR(MP_QSTR_output_len), mp_obj_new_int_from_uint(output_numel));
    mp_obj_dict_store(dict,
        MP_OBJ_NEW_QSTR(MP_QSTR_ops),        mp_obj_new_int_from_uint(ops));
    mp_obj_dict_store(dict,
        MP_OBJ_NEW_QSTR(MP_QSTR_weights),    mp_obj_new_int_from_uint(weights));
    return dict;
}
MP_DEFINE_CONST_FUN_OBJ_1(nxgraph_probe_obj, nxgraph_probe);

// nxgraph.run(path: str, input: bytes, out: bytearray) -> dict
//   input must be exactly probe()["input_len"]*4 bytes of little-endian f32;
//   out must hold at least probe()["output_len"]*4 bytes and receives the
//   output tensor in the same layout.
static mp_obj_t nxgraph_run(mp_obj_t path_obj, mp_obj_t input_obj, mp_obj_t out_obj) {
    audio_tick_refuse();
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);

    mp_buffer_info_t in_buf;
    mp_get_buffer_raise(input_obj, &in_buf, MP_BUFFER_READ);
    mp_buffer_info_t out_buf;
    mp_get_buffer_raise(out_obj, &out_buf, MP_BUFFER_WRITE);

    unsigned int output_len = 0, npu_matvecs = 0, cpu_matvecs = 0;
    int rc = nexusai_nxgraph_run(
        (const unsigned char *)path,   (unsigned int)path_len,
        (const unsigned char *)in_buf.buf, (unsigned int)in_buf.len,
        (unsigned char *)out_buf.buf,  (unsigned int)out_buf.len,
        &output_len, &npu_matvecs, &cpu_matvecs);
    if (rc == -2) {
        mp_raise_msg(&mp_type_ValueError,
            MP_ERROR_TEXT("nxgraph: input length != probe input_len*4"));
    }
    if (rc == -3) {
        mp_raise_msg(&mp_type_ValueError,
            MP_ERROR_TEXT("nxgraph: output buffer < probe output_len*4"));
    }
    if (rc != 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("nxgraph: run failed"));
    }

    mp_obj_t dict = mp_obj_new_dict(3);
    mp_obj_dict_store(dict,
        MP_OBJ_NEW_QSTR(MP_QSTR_output_len),   mp_obj_new_int_from_uint(output_len));
    mp_obj_dict_store(dict,
        MP_OBJ_NEW_QSTR(MP_QSTR_npu_matvecs),  mp_obj_new_int_from_uint(npu_matvecs));
    mp_obj_dict_store(dict,
        MP_OBJ_NEW_QSTR(MP_QSTR_cpu_matvecs),  mp_obj_new_int_from_uint(cpu_matvecs));
    return dict;
}
MP_DEFINE_CONST_FUN_OBJ_3(nxgraph_run_obj, nxgraph_run);

static const mp_rom_map_elem_t nxgraph_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR_nxgraph) },
    { MP_ROM_QSTR(MP_QSTR_probe),    MP_ROM_PTR(&nxgraph_probe_obj) },
    { MP_ROM_QSTR(MP_QSTR_run),      MP_ROM_PTR(&nxgraph_run_obj) },
};
MP_DEFINE_CONST_DICT(nxgraph_module_globals, nxgraph_module_globals_table);

const mp_obj_module_t mp_module_nxgraph = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&nxgraph_module_globals,
};

MP_REGISTER_MODULE(MP_QSTR_nxgraph, mp_module_nxgraph);

// ─── Native '_openvino' module ───────────────────────────────────────────────
//
// In-kernel OpenVINO Runtime.  Surface mirrors ov::Core / ov::CompiledModel /
// ov::InferRequest from the OpenVINO 2024.x C API.  Each call delegates to
// the Rust runtime in src/kernel/openvino.rs.
//
// Typical Python usage:
//   import _openvino as ov
//   m = ov.read_model("model.xml")                 # returns int handle
//   c = ov.compile_model(m, ov.NPU, ov.LATENCY)    # returns int handle
//   r = ov.create_request(c)                       # returns int handle
//   ov.set_input(r, input_bytes)
//   res = ov.infer(r)
//   # res = {"device": int, "output_len": int, "job_id": int}
//   ov.release_request(r); ov.release_compiled(c)

extern int          nexusai_ov_read_model(const unsigned char *path, unsigned int path_len);
extern int          nexusai_ov_compile_model(unsigned int model_handle,
                                             unsigned int device_code,
                                             unsigned int hint_code);
extern int          nexusai_ov_create_request(unsigned int compiled_handle);
extern int          nexusai_ov_set_input(unsigned int request_handle,
                                         const unsigned char *input, unsigned int input_len);
extern int          nexusai_ov_infer(unsigned int request_handle,
                                     unsigned char *out_device_code,
                                     unsigned int  *out_output_len,
                                     unsigned int  *out_job_id);
extern int          nexusai_ov_release_request(unsigned int request_handle);
extern int          nexusai_ov_release_compiled(unsigned int compiled_handle);
extern unsigned int nexusai_ov_clear_all(void);
extern void         nexusai_ov_available_devices(unsigned char *out_mask);

static mp_obj_t ov_read_model(mp_obj_t path_obj) {
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);
    int handle = nexusai_ov_read_model(
        (const unsigned char *)path, (unsigned int)path_len);
    if (handle < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("openvino: read_model failed"));
    }
    return mp_obj_new_int(handle);
}
MP_DEFINE_CONST_FUN_OBJ_1(ov_read_model_obj, ov_read_model);

static mp_obj_t ov_compile_model(size_t n_args, const mp_obj_t *args) {
    // compile_model(model_handle, device_code, hint_code=UNDEFINED)
    unsigned int model_handle = (unsigned int)mp_obj_get_int(args[0]);
    unsigned int device_code  = (unsigned int)mp_obj_get_int(args[1]);
    unsigned int hint_code    = (n_args >= 3) ? (unsigned int)mp_obj_get_int(args[2]) : 3u;
    int handle = nexusai_ov_compile_model(model_handle, device_code, hint_code);
    if (handle < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("openvino: compile_model failed"));
    }
    return mp_obj_new_int(handle);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(ov_compile_model_obj, 2, 3, ov_compile_model);

static mp_obj_t ov_create_request(mp_obj_t compiled_obj) {
    unsigned int compiled_handle = (unsigned int)mp_obj_get_int(compiled_obj);
    int handle = nexusai_ov_create_request(compiled_handle);
    if (handle < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("openvino: create_request failed"));
    }
    return mp_obj_new_int(handle);
}
MP_DEFINE_CONST_FUN_OBJ_1(ov_create_request_obj, ov_create_request);

static mp_obj_t ov_set_input(mp_obj_t request_obj, mp_obj_t input_obj) {
    unsigned int request_handle = (unsigned int)mp_obj_get_int(request_obj);
    mp_buffer_info_t bufinfo;
    mp_get_buffer_raise(input_obj, &bufinfo, MP_BUFFER_READ);
    int rc = nexusai_ov_set_input(request_handle,
        (const unsigned char *)bufinfo.buf, (unsigned int)bufinfo.len);
    if (rc != 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("openvino: set_input failed"));
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(ov_set_input_obj, ov_set_input);

static mp_obj_t ov_infer(mp_obj_t request_obj) {
    audio_tick_refuse();
    unsigned int request_handle = (unsigned int)mp_obj_get_int(request_obj);
    unsigned char device = 0xFF;
    unsigned int  output_len = 0;
    unsigned int  job_id = 0;
    int rc = nexusai_ov_infer(request_handle, &device, &output_len, &job_id);
    if (rc != 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("openvino: infer failed"));
    }
    mp_obj_t dict = mp_obj_new_dict(3);
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_device),     mp_obj_new_int(device));
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_output_len), mp_obj_new_int(output_len));
    mp_obj_dict_store(dict, MP_OBJ_NEW_QSTR(MP_QSTR_job_id),     mp_obj_new_int(job_id));
    return dict;
}
MP_DEFINE_CONST_FUN_OBJ_1(ov_infer_obj, ov_infer);

static mp_obj_t ov_release_request(mp_obj_t request_obj) {
    unsigned int request_handle = (unsigned int)mp_obj_get_int(request_obj);
    return mp_obj_new_int(nexusai_ov_release_request(request_handle));
}
MP_DEFINE_CONST_FUN_OBJ_1(ov_release_request_obj, ov_release_request);

static mp_obj_t ov_release_compiled(mp_obj_t compiled_obj) {
    unsigned int compiled_handle = (unsigned int)mp_obj_get_int(compiled_obj);
    return mp_obj_new_int(nexusai_ov_release_compiled(compiled_handle));
}
MP_DEFINE_CONST_FUN_OBJ_1(ov_release_compiled_obj, ov_release_compiled);

static mp_obj_t ov_clear_all(void) {
    return mp_obj_new_int(nexusai_ov_clear_all());
}
MP_DEFINE_CONST_FUN_OBJ_0(ov_clear_all_obj, ov_clear_all);

static mp_obj_t ov_available_devices(void) {
    unsigned char mask = 0;
    nexusai_ov_available_devices(&mask);
    return mp_obj_new_int(mask);
}
MP_DEFINE_CONST_FUN_OBJ_0(ov_available_devices_obj, ov_available_devices);

static const mp_rom_map_elem_t openvino_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),         MP_ROM_QSTR(MP_QSTR__openvino) },
    { MP_ROM_QSTR(MP_QSTR_read_model),       MP_ROM_PTR(&ov_read_model_obj) },
    { MP_ROM_QSTR(MP_QSTR_compile_model),    MP_ROM_PTR(&ov_compile_model_obj) },
    { MP_ROM_QSTR(MP_QSTR_create_request),   MP_ROM_PTR(&ov_create_request_obj) },
    { MP_ROM_QSTR(MP_QSTR_set_input),        MP_ROM_PTR(&ov_set_input_obj) },
    { MP_ROM_QSTR(MP_QSTR_infer),            MP_ROM_PTR(&ov_infer_obj) },
    { MP_ROM_QSTR(MP_QSTR_release_request),  MP_ROM_PTR(&ov_release_request_obj) },
    { MP_ROM_QSTR(MP_QSTR_release_compiled), MP_ROM_PTR(&ov_release_compiled_obj) },
    { MP_ROM_QSTR(MP_QSTR_clear_all),        MP_ROM_PTR(&ov_clear_all_obj) },
    { MP_ROM_QSTR(MP_QSTR_available_devices),MP_ROM_PTR(&ov_available_devices_obj) },
    // Device-code constants — mirror kernel::openvino::Device discriminants.
    { MP_ROM_QSTR(MP_QSTR_CPU),    MP_ROM_INT(0) },
    { MP_ROM_QSTR(MP_QSTR_NPU),    MP_ROM_INT(1) },
    { MP_ROM_QSTR(MP_QSTR_AUTO),   MP_ROM_INT(2) },
    { MP_ROM_QSTR(MP_QSTR_HETERO), MP_ROM_INT(3) },
    { MP_ROM_QSTR(MP_QSTR_MULTI),  MP_ROM_INT(4) },
    // Performance-hint constants.
    { MP_ROM_QSTR(MP_QSTR_LATENCY),               MP_ROM_INT(0) },
    { MP_ROM_QSTR(MP_QSTR_THROUGHPUT),            MP_ROM_INT(1) },
    { MP_ROM_QSTR(MP_QSTR_CUMULATIVE_THROUGHPUT), MP_ROM_INT(2) },
    { MP_ROM_QSTR(MP_QSTR_UNDEFINED),             MP_ROM_INT(3) },
};
MP_DEFINE_CONST_DICT(openvino_module_globals, openvino_module_globals_table);

const mp_obj_module_t mp_module_openvino = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&openvino_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__openvino, mp_module_openvino);

// ─── _npaccel — hardware-accelerated numpy math ──────────────────────────────
// All functions operate on raw bytes (IEEE-754 float32 little-endian).
// The hot inner loops are in Rust; on AArch64 the compiler can auto-vectorise
// with NEON.  Each function is also callable from numpy.py via the transparent
// dispatch layer there.

extern int  nexusai_np_dot(const unsigned char *a, unsigned int a_len,
                          const unsigned char *b, unsigned int b_len,
                          unsigned int *out_bits);
extern int  nexusai_np_elementwise(const unsigned char *a, const unsigned char *b,
                                  unsigned char *out, unsigned int n_bytes, unsigned char op);
extern int  nexusai_np_activate(unsigned char *data, unsigned int n_bytes, unsigned char act);
extern int  nexusai_np_softmax(unsigned char *data, unsigned int n_bytes);
extern int  nexusai_np_reduce(const unsigned char *data, unsigned int n_bytes,
                             unsigned char op, unsigned int *out_bits);
extern int  nexusai_np_clip(unsigned char *data, unsigned int n_bytes,
                           unsigned int lo_bits, unsigned int hi_bits);

// Helper: raise RuntimeError for a bad rc.
static void _np_check(int rc, const char *msg) {
    if (rc != 0) mp_raise_msg(&mp_type_RuntimeError, msg);
}

// _npaccel.dot(a: bytes, b: bytes) -> float
static mp_obj_t npaccel_dot(mp_obj_t a_obj, mp_obj_t b_obj) {
    mp_buffer_info_t ai, bi;
    mp_get_buffer_raise(a_obj, &ai, MP_BUFFER_READ);
    mp_get_buffer_raise(b_obj, &bi, MP_BUFFER_READ);
    unsigned int bits = 0;
    _np_check(nexusai_np_dot(ai.buf, (unsigned int)ai.len,
                            bi.buf, (unsigned int)bi.len, &bits),
              MP_ERROR_TEXT("_npaccel.dot failed"));
    // Re-interpret IEEE-754 bits as a Python float (via union)
    float fval;
    __builtin_memcpy(&fval, &bits, 4);
    return mp_obj_new_float((mp_float_t)fval);
}
MP_DEFINE_CONST_FUN_OBJ_2(npaccel_dot_obj, npaccel_dot);

// _npaccel.elementwise(a: bytes, b: bytes, op: int) -> bytes
// op: 0=add 1=sub 2=mul 3=div
static mp_obj_t npaccel_elementwise(mp_obj_t a_obj, mp_obj_t b_obj, mp_obj_t op_obj) {
    mp_buffer_info_t ai, bi;
    mp_get_buffer_raise(a_obj, &ai, MP_BUFFER_READ);
    mp_get_buffer_raise(b_obj, &bi, MP_BUFFER_READ);
    if (ai.len != bi.len)
        mp_raise_msg(&mp_type_ValueError, MP_ERROR_TEXT("_npaccel.elementwise: length mismatch"));
    unsigned char op = (unsigned char)mp_obj_get_int(op_obj);
    // Allocate output bytearray
    vstr_t vstr;
    vstr_init_len(&vstr, ai.len);
    _np_check(nexusai_np_elementwise(
                ai.buf, bi.buf, (unsigned char *)vstr.buf,
                (unsigned int)ai.len, op),
              MP_ERROR_TEXT("_npaccel.elementwise failed"));
    return mp_obj_new_bytes_from_vstr(&vstr);
}
MP_DEFINE_CONST_FUN_OBJ_3(npaccel_elementwise_obj, npaccel_elementwise);

// _npaccel.activate(data: bytes, act: int) -> bytes
// act: 0=relu 1=tanh 2=sigmoid 3=abs 4=neg 5=sqrt
static mp_obj_t npaccel_activate(mp_obj_t data_obj, mp_obj_t act_obj) {
    mp_buffer_info_t di;
    mp_get_buffer_raise(data_obj, &di, MP_BUFFER_READ);
    unsigned char act = (unsigned char)mp_obj_get_int(act_obj);
    vstr_t vstr;
    vstr_init_len(&vstr, di.len);
    __builtin_memcpy(vstr.buf, di.buf, di.len);
    _np_check(nexusai_np_activate(
                (unsigned char *)vstr.buf, (unsigned int)vstr.len, act),
              MP_ERROR_TEXT("_npaccel.activate failed"));
    return mp_obj_new_bytes_from_vstr(&vstr);
}
MP_DEFINE_CONST_FUN_OBJ_2(npaccel_activate_obj, npaccel_activate);

// _npaccel.softmax(data: bytes) -> bytes
static mp_obj_t npaccel_softmax(mp_obj_t data_obj) {
    mp_buffer_info_t di;
    mp_get_buffer_raise(data_obj, &di, MP_BUFFER_READ);
    vstr_t vstr;
    vstr_init_len(&vstr, di.len);
    __builtin_memcpy(vstr.buf, di.buf, di.len);
    _np_check(nexusai_np_softmax(
                (unsigned char *)vstr.buf, (unsigned int)vstr.len),
              MP_ERROR_TEXT("_npaccel.softmax failed"));
    return mp_obj_new_bytes_from_vstr(&vstr);
}
MP_DEFINE_CONST_FUN_OBJ_1(npaccel_softmax_obj, npaccel_softmax);

// _npaccel.reduce(data: bytes, op: int) -> float  (argmax/argmin return int)
// op: 0=sum 1=min 2=max 3=argmax 4=argmin 5=mean
static mp_obj_t npaccel_reduce(mp_obj_t data_obj, mp_obj_t op_obj) {
    mp_buffer_info_t di;
    mp_get_buffer_raise(data_obj, &di, MP_BUFFER_READ);
    unsigned char op = (unsigned char)mp_obj_get_int(op_obj);
    unsigned int  bits = 0;
    _np_check(nexusai_np_reduce(
                (const unsigned char *)di.buf, (unsigned int)di.len, op, &bits),
              MP_ERROR_TEXT("_npaccel.reduce failed"));
    if (op == 3 || op == 4) {
        // argmax / argmin: result is an integer index
        return mp_obj_new_int((mp_int_t)bits);
    }
    float fval;
    __builtin_memcpy(&fval, &bits, 4);
    return mp_obj_new_float((mp_float_t)fval);
}
MP_DEFINE_CONST_FUN_OBJ_2(npaccel_reduce_obj, npaccel_reduce);

// _npaccel.clip_inplace(data: bytes, lo: float, hi: float) -> bytes
static mp_obj_t npaccel_clip_inplace(size_t n_args, const mp_obj_t *args) {
    mp_buffer_info_t di;
    mp_get_buffer_raise(args[0], &di, MP_BUFFER_READ);
    float lo = (float)mp_obj_get_float(args[1]);
    float hi = (float)mp_obj_get_float(args[2]);
    unsigned int lo_bits, hi_bits;
    __builtin_memcpy(&lo_bits, &lo, 4);
    __builtin_memcpy(&hi_bits, &hi, 4);
    vstr_t vstr;
    vstr_init_len(&vstr, di.len);
    __builtin_memcpy(vstr.buf, di.buf, di.len);
    _np_check(nexusai_np_clip(
                (unsigned char *)vstr.buf, (unsigned int)vstr.len,
                lo_bits, hi_bits),
              MP_ERROR_TEXT("_npaccel.clip_inplace failed"));
    return mp_obj_new_bytes_from_vstr(&vstr);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(npaccel_clip_inplace_obj, 3, 3, npaccel_clip_inplace);

static const mp_rom_map_elem_t npaccel_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),      MP_ROM_QSTR(MP_QSTR__npaccel) },
    { MP_ROM_QSTR(MP_QSTR_dot),           MP_ROM_PTR(&npaccel_dot_obj) },
    { MP_ROM_QSTR(MP_QSTR_elementwise),   MP_ROM_PTR(&npaccel_elementwise_obj) },
    { MP_ROM_QSTR(MP_QSTR_activate),      MP_ROM_PTR(&npaccel_activate_obj) },
    { MP_ROM_QSTR(MP_QSTR_softmax),       MP_ROM_PTR(&npaccel_softmax_obj) },
    { MP_ROM_QSTR(MP_QSTR_reduce),        MP_ROM_PTR(&npaccel_reduce_obj) },
    { MP_ROM_QSTR(MP_QSTR_clip_inplace),  MP_ROM_PTR(&npaccel_clip_inplace_obj) },
};
MP_DEFINE_CONST_DICT(npaccel_module_globals, npaccel_module_globals_table);

const mp_obj_module_t mp_module_npaccel = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&npaccel_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__npaccel, mp_module_npaccel);

// ─── _skaccel — sklearn/skimage/scipy.sparse hot-path module ─────────────────
//
// Buffer encoding mirrors _npaccel: bytes objects holding contiguous f32/i32.
// Each Rust FFI returns 0 on success or negative on failure; we raise a
// MicroPython RuntimeError on failure so user code can catch it.

extern int32_t nexusai_skaccel_csr_dense_matvec(
    const uint8_t *data, uint32_t data_len,
    const uint8_t *indices, uint32_t indices_len,
    const uint8_t *indptr, uint32_t indptr_len,
    const uint8_t *x, uint32_t x_len,
    uint8_t *y, uint32_t y_len);

extern int32_t nexusai_skaccel_csr_dense_matmat(
    const uint8_t *data, uint32_t data_len,
    const uint8_t *indices, uint32_t indices_len,
    const uint8_t *indptr, uint32_t indptr_len,
    const uint8_t *x, uint32_t x_len,
    uint32_t p,
    uint8_t *y, uint32_t y_len);

extern int32_t nexusai_skaccel_coo_to_csr(
    const uint8_t *rows, uint32_t rows_len,
    const uint8_t *cols, uint32_t cols_len,
    const uint8_t *data, uint32_t data_len,
    uint32_t m, uint32_t n,
    uint8_t *data_out, uint32_t data_out_len,
    uint8_t *indices_out, uint32_t indices_out_len,
    uint8_t *indptr_out, uint32_t indptr_out_len);

extern int32_t nexusai_skaccel_logistic_grad(
    const uint8_t *x, uint32_t x_len,
    const uint8_t *y, uint32_t y_len,
    const uint8_t *w, uint32_t w_len,
    uint8_t *grad_out, uint32_t grad_out_len,
    uint32_t n_features);

extern int32_t nexusai_skaccel_tree_best_split(
    const uint8_t *x, uint32_t x_len,
    const uint8_t *y, uint32_t y_len,
    const uint8_t *indices, uint32_t indices_len,
    uint32_t n_features,
    uint8_t criterion,
    uint32_t n_classes,
    uint8_t *out_triple, uint32_t out_triple_len);

extern int32_t nexusai_skaccel_kmeans_step(
    const uint8_t *x, uint32_t x_len,
    const uint8_t *centroids_in, uint32_t centroids_in_len,
    uint8_t *centroids_out, uint32_t centroids_out_len,
    uint8_t *labels_out, uint32_t labels_out_len,
    uint8_t *inertia_out, uint32_t inertia_out_len,
    uint32_t n_features, uint32_t n_clusters);

extern int32_t nexusai_skaccel_pca_power_iter(
    const uint8_t *x, uint32_t x_len,
    uint8_t *b, uint32_t b_len,
    uint8_t *lambda_out, uint32_t lambda_out_len,
    uint32_t n_features);

extern int32_t nexusai_skaccel_gauss_blur_u8(
    const uint8_t *img_in, uint32_t img_in_len,
    uint8_t *img_out, uint32_t img_out_len,
    uint32_t width, uint32_t height,
    const uint8_t *kernel, uint32_t kernel_len);

extern int32_t nexusai_skaccel_sobel_u8(
    const uint8_t *img_in, uint32_t img_in_len,
    uint8_t *img_out, uint32_t img_out_len,
    uint32_t width, uint32_t height);

extern int32_t nexusai_skaccel_otsu_from_hist(
    const uint8_t *hist, uint32_t hist_len,
    uint8_t *out_threshold, uint32_t out_threshold_len);

extern int32_t nexusai_skaccel_warp_bilinear_u8(
    const uint8_t *img_in, uint32_t img_in_len,
    uint8_t *img_out, uint32_t img_out_len,
    uint32_t width, uint32_t height,
    const uint8_t *matrix, uint32_t matrix_len);

extern int32_t nexusai_skaccel_canny_nms_hyst(
    const uint8_t *magnitude, uint32_t magnitude_len,
    const uint8_t *direction, uint32_t direction_len,
    uint8_t *edges_out, uint32_t edges_out_len,
    uint32_t width, uint32_t height,
    uint32_t low, uint32_t high);

extern int32_t nexusai_skaccel_watershed(
    const uint8_t *image, uint32_t image_len,
    const uint8_t *markers, uint32_t markers_len,
    const uint8_t *mask, uint32_t mask_len,
    uint8_t *labels_out, uint32_t labels_out_len,
    uint32_t width, uint32_t height);

extern int32_t nexusai_skaccel_slic_step(
    const uint8_t *pixels, uint32_t pixels_len,
    const uint8_t *centroids_in, uint32_t centroids_in_len,
    uint8_t *centroids_out, uint32_t centroids_out_len,
    uint8_t *labels_out, uint32_t labels_out_len,
    uint32_t step, uint32_t compactness_bits,
    uint32_t width, uint32_t height);

extern int32_t nexusai_skaccel_fft2_real(
    const uint8_t *img_in, uint32_t img_in_len,
    uint8_t *out_re, uint32_t out_re_len,
    uint8_t *out_im, uint32_t out_im_len,
    uint32_t width, uint32_t height);

extern int32_t nexusai_skaccel_ifft2_real(
    const uint8_t *in_re, uint32_t in_re_len,
    const uint8_t *in_im, uint32_t in_im_len,
    uint8_t *out, uint32_t out_len,
    uint32_t width, uint32_t height);

// _skaccel.csr_dense_matvec(data, indices, indptr, x, y) -> y  (in-place fill)
static mp_obj_t skaccel_csr_dense_matvec(size_t n_args, const mp_obj_t *args) {
    if (n_args != 5) mp_raise_TypeError(MP_ERROR_TEXT("expected 5 args"));
    mp_buffer_info_t bd, bi, bp, bx, by;
    mp_get_buffer_raise(args[0], &bd, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bi, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bp, MP_BUFFER_READ);
    mp_get_buffer_raise(args[3], &bx, MP_BUFFER_READ);
    mp_get_buffer_raise(args[4], &by, MP_BUFFER_RW);
    int32_t r = nexusai_skaccel_csr_dense_matvec(
        bd.buf, bd.len, bi.buf, bi.len, bp.buf, bp.len,
        bx.buf, bx.len, by.buf, by.len);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.csr_dense_matvec failed"));
    return args[4];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_csr_dense_matvec_obj, 5, 5, skaccel_csr_dense_matvec);

// _skaccel.csr_dense_matmat(data, indices, indptr, x, p, y) -> y
static mp_obj_t skaccel_csr_dense_matmat(size_t n_args, const mp_obj_t *args) {
    if (n_args != 6) mp_raise_TypeError(MP_ERROR_TEXT("expected 6 args"));
    mp_buffer_info_t bd, bi, bp, bx, by;
    mp_get_buffer_raise(args[0], &bd, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bi, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bp, MP_BUFFER_READ);
    mp_get_buffer_raise(args[3], &bx, MP_BUFFER_READ);
    uint32_t p = (uint32_t) mp_obj_get_int(args[4]);
    mp_get_buffer_raise(args[5], &by, MP_BUFFER_RW);
    int32_t r = nexusai_skaccel_csr_dense_matmat(
        bd.buf, bd.len, bi.buf, bi.len, bp.buf, bp.len,
        bx.buf, bx.len, p, by.buf, by.len);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.csr_dense_matmat failed"));
    return args[5];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_csr_dense_matmat_obj, 6, 6, skaccel_csr_dense_matmat);

// _skaccel.coo_to_csr(rows, cols, data, m, n, data_out, indices_out, indptr_out) -> indptr_out
static mp_obj_t skaccel_coo_to_csr(size_t n_args, const mp_obj_t *args) {
    if (n_args != 8) mp_raise_TypeError(MP_ERROR_TEXT("expected 8 args"));
    mp_buffer_info_t br, bc, bd, bdo, bio, bpo;
    mp_get_buffer_raise(args[0], &br, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bc, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bd, MP_BUFFER_READ);
    uint32_t m = (uint32_t) mp_obj_get_int(args[3]);
    uint32_t n = (uint32_t) mp_obj_get_int(args[4]);
    mp_get_buffer_raise(args[5], &bdo, MP_BUFFER_RW);
    mp_get_buffer_raise(args[6], &bio, MP_BUFFER_RW);
    mp_get_buffer_raise(args[7], &bpo, MP_BUFFER_RW);
    int32_t r = nexusai_skaccel_coo_to_csr(
        br.buf, br.len, bc.buf, bc.len, bd.buf, bd.len, m, n,
        bdo.buf, bdo.len, bio.buf, bio.len, bpo.buf, bpo.len);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.coo_to_csr failed"));
    return args[7];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_coo_to_csr_obj, 8, 8, skaccel_coo_to_csr);

// _skaccel.logistic_grad(x, y, w, grad_out, n_features) -> grad_out
static mp_obj_t skaccel_logistic_grad(size_t n_args, const mp_obj_t *args) {
    if (n_args != 5) mp_raise_TypeError(MP_ERROR_TEXT("expected 5 args"));
    mp_buffer_info_t bx, by, bw, bg;
    mp_get_buffer_raise(args[0], &bx, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &by, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bw, MP_BUFFER_READ);
    mp_get_buffer_raise(args[3], &bg, MP_BUFFER_RW);
    uint32_t nf = (uint32_t) mp_obj_get_int(args[4]);
    int32_t r = nexusai_skaccel_logistic_grad(
        bx.buf, bx.len, by.buf, by.len, bw.buf, bw.len,
        bg.buf, bg.len, nf);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.logistic_grad failed"));
    return args[3];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_logistic_grad_obj, 5, 5, skaccel_logistic_grad);

// _skaccel.tree_best_split(x, y, indices, n_features, criterion, n_classes, out_triple) -> out_triple
static mp_obj_t skaccel_tree_best_split(size_t n_args, const mp_obj_t *args) {
    if (n_args != 7) mp_raise_TypeError(MP_ERROR_TEXT("expected 7 args"));
    mp_buffer_info_t bx, by, bidx, bout;
    mp_get_buffer_raise(args[0], &bx, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &by, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bidx, MP_BUFFER_READ);
    uint32_t nf = (uint32_t) mp_obj_get_int(args[3]);
    uint8_t crit = (uint8_t) mp_obj_get_int(args[4]);
    uint32_t nc = (uint32_t) mp_obj_get_int(args[5]);
    mp_get_buffer_raise(args[6], &bout, MP_BUFFER_RW);
    int32_t r = nexusai_skaccel_tree_best_split(
        bx.buf, bx.len, by.buf, by.len, bidx.buf, bidx.len,
        nf, crit, nc, bout.buf, bout.len);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.tree_best_split failed"));
    return args[6];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_tree_best_split_obj, 7, 7, skaccel_tree_best_split);

// _skaccel.kmeans_step(x, centroids_in, centroids_out, labels_out, inertia_out, n_features, n_clusters) -> centroids_out
static mp_obj_t skaccel_kmeans_step(size_t n_args, const mp_obj_t *args) {
    if (n_args != 7) mp_raise_TypeError(MP_ERROR_TEXT("expected 7 args"));
    mp_buffer_info_t bx, bcin, bcout, blbl, bin;
    mp_get_buffer_raise(args[0], &bx, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bcin, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bcout, MP_BUFFER_RW);
    mp_get_buffer_raise(args[3], &blbl, MP_BUFFER_RW);
    mp_get_buffer_raise(args[4], &bin, MP_BUFFER_RW);
    uint32_t nf = (uint32_t) mp_obj_get_int(args[5]);
    uint32_t nc = (uint32_t) mp_obj_get_int(args[6]);
    int32_t r = nexusai_skaccel_kmeans_step(
        bx.buf, bx.len, bcin.buf, bcin.len,
        bcout.buf, bcout.len, blbl.buf, blbl.len,
        bin.buf, bin.len, nf, nc);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.kmeans_step failed"));
    return args[2];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_kmeans_step_obj, 7, 7, skaccel_kmeans_step);

// _skaccel.pca_power_iter(x, b, lambda_out, n_features) -> b
static mp_obj_t skaccel_pca_power_iter(size_t n_args, const mp_obj_t *args) {
    if (n_args != 4) mp_raise_TypeError(MP_ERROR_TEXT("expected 4 args"));
    mp_buffer_info_t bx, bb, bl;
    mp_get_buffer_raise(args[0], &bx, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bb, MP_BUFFER_RW);
    mp_get_buffer_raise(args[2], &bl, MP_BUFFER_RW);
    uint32_t nf = (uint32_t) mp_obj_get_int(args[3]);
    int32_t r = nexusai_skaccel_pca_power_iter(
        bx.buf, bx.len, bb.buf, bb.len, bl.buf, bl.len, nf);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.pca_power_iter failed"));
    return args[1];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_pca_power_iter_obj, 4, 4, skaccel_pca_power_iter);

// _skaccel.gauss_blur_u8(img_in, img_out, width, height, kernel) -> img_out
static mp_obj_t skaccel_gauss_blur_u8(size_t n_args, const mp_obj_t *args) {
    if (n_args != 5) mp_raise_TypeError(MP_ERROR_TEXT("expected 5 args"));
    mp_buffer_info_t bi, bo, bk;
    mp_get_buffer_raise(args[0], &bi, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bo, MP_BUFFER_RW);
    uint32_t w = (uint32_t) mp_obj_get_int(args[2]);
    uint32_t h = (uint32_t) mp_obj_get_int(args[3]);
    mp_get_buffer_raise(args[4], &bk, MP_BUFFER_READ);
    int32_t r = nexusai_skaccel_gauss_blur_u8(
        bi.buf, bi.len, bo.buf, bo.len, w, h, bk.buf, bk.len);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.gauss_blur_u8 failed"));
    return args[1];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_gauss_blur_u8_obj, 5, 5, skaccel_gauss_blur_u8);

// _skaccel.sobel_u8(img_in, img_out, width, height) -> img_out
static mp_obj_t skaccel_sobel_u8(size_t n_args, const mp_obj_t *args) {
    if (n_args != 4) mp_raise_TypeError(MP_ERROR_TEXT("expected 4 args"));
    mp_buffer_info_t bi, bo;
    mp_get_buffer_raise(args[0], &bi, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bo, MP_BUFFER_RW);
    uint32_t w = (uint32_t) mp_obj_get_int(args[2]);
    uint32_t h = (uint32_t) mp_obj_get_int(args[3]);
    int32_t r = nexusai_skaccel_sobel_u8(bi.buf, bi.len, bo.buf, bo.len, w, h);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.sobel_u8 failed"));
    return args[1];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_sobel_u8_obj, 4, 4, skaccel_sobel_u8);

// _skaccel.otsu_from_hist(hist, out_threshold) -> out_threshold
static mp_obj_t skaccel_otsu_from_hist(size_t n_args, const mp_obj_t *args) {
    if (n_args != 2) mp_raise_TypeError(MP_ERROR_TEXT("expected 2 args"));
    mp_buffer_info_t bh, bt;
    mp_get_buffer_raise(args[0], &bh, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bt, MP_BUFFER_RW);
    int32_t r = nexusai_skaccel_otsu_from_hist(bh.buf, bh.len, bt.buf, bt.len);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.otsu_from_hist failed"));
    return args[1];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_otsu_from_hist_obj, 2, 2, skaccel_otsu_from_hist);

// _skaccel.warp_bilinear_u8(img_in, img_out, width, height, matrix) -> img_out
static mp_obj_t skaccel_warp_bilinear_u8(size_t n_args, const mp_obj_t *args) {
    if (n_args != 5) mp_raise_TypeError(MP_ERROR_TEXT("expected 5 args"));
    mp_buffer_info_t bi, bo, bm;
    mp_get_buffer_raise(args[0], &bi, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bo, MP_BUFFER_RW);
    uint32_t w = (uint32_t) mp_obj_get_int(args[2]);
    uint32_t h = (uint32_t) mp_obj_get_int(args[3]);
    mp_get_buffer_raise(args[4], &bm, MP_BUFFER_READ);
    int32_t r = nexusai_skaccel_warp_bilinear_u8(
        bi.buf, bi.len, bo.buf, bo.len, w, h, bm.buf, bm.len);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.warp_bilinear_u8 failed"));
    return args[1];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_warp_bilinear_u8_obj, 5, 5, skaccel_warp_bilinear_u8);

// _skaccel.canny_nms_hyst(magnitude, direction, edges_out, width, height, low, high) -> edges_out
static mp_obj_t skaccel_canny_nms_hyst(size_t n_args, const mp_obj_t *args) {
    if (n_args != 7) mp_raise_TypeError(MP_ERROR_TEXT("expected 7 args"));
    mp_buffer_info_t bm, bd, bo;
    mp_get_buffer_raise(args[0], &bm, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bd, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bo, MP_BUFFER_RW);
    uint32_t w   = (uint32_t) mp_obj_get_int(args[3]);
    uint32_t h   = (uint32_t) mp_obj_get_int(args[4]);
    uint32_t lo  = (uint32_t) mp_obj_get_int(args[5]);
    uint32_t hi  = (uint32_t) mp_obj_get_int(args[6]);
    int32_t r = nexusai_skaccel_canny_nms_hyst(
        bm.buf, bm.len, bd.buf, bd.len, bo.buf, bo.len, w, h, lo, hi);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.canny_nms_hyst failed"));
    return args[2];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_canny_nms_hyst_obj, 7, 7, skaccel_canny_nms_hyst);

// _skaccel.watershed(image, markers, mask, labels_out, width, height) -> labels_out
// `mask` may be a zero-length bytes/bytearray (or any zero-length buffer) to
// indicate "no mask".
static mp_obj_t skaccel_watershed(size_t n_args, const mp_obj_t *args) {
    if (n_args != 6) mp_raise_TypeError(MP_ERROR_TEXT("expected 6 args"));
    mp_buffer_info_t bi, bm, bk, bo;
    mp_get_buffer_raise(args[0], &bi, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bm, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bk, MP_BUFFER_READ);
    mp_get_buffer_raise(args[3], &bo, MP_BUFFER_RW);
    uint32_t w = (uint32_t) mp_obj_get_int(args[4]);
    uint32_t h = (uint32_t) mp_obj_get_int(args[5]);
    int32_t r = nexusai_skaccel_watershed(
        bi.buf, bi.len, bm.buf, bm.len,
        bk.buf, bk.len, bo.buf, bo.len, w, h);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.watershed failed"));
    return args[3];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_watershed_obj, 6, 6, skaccel_watershed);

// _skaccel.slic_step(pixels, centroids_in, centroids_out, labels_out,
//                    step, compactness, width, height) -> centroids_out
static mp_obj_t skaccel_slic_step(size_t n_args, const mp_obj_t *args) {
    if (n_args != 8) mp_raise_TypeError(MP_ERROR_TEXT("expected 8 args"));
    mp_buffer_info_t bp, bcin, bcout, blbl;
    mp_get_buffer_raise(args[0], &bp, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bcin, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bcout, MP_BUFFER_RW);
    mp_get_buffer_raise(args[3], &blbl, MP_BUFFER_RW);
    uint32_t step = (uint32_t) mp_obj_get_int(args[4]);
    float    cmp  = (float)    mp_obj_get_float(args[5]);
    uint32_t w    = (uint32_t) mp_obj_get_int(args[6]);
    uint32_t h    = (uint32_t) mp_obj_get_int(args[7]);
    union { float f; uint32_t u; } pun;
    pun.f = cmp;
    int32_t r = nexusai_skaccel_slic_step(
        bp.buf, bp.len, bcin.buf, bcin.len,
        bcout.buf, bcout.len, blbl.buf, blbl.len,
        step, pun.u, w, h);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.slic_step failed"));
    return args[2];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_slic_step_obj, 8, 8, skaccel_slic_step);

// _skaccel.fft2_real(img_in, out_re, out_im, width, height) -> out_re
static mp_obj_t skaccel_fft2_real(size_t n_args, const mp_obj_t *args) {
    if (n_args != 5) mp_raise_TypeError(MP_ERROR_TEXT("expected 5 args"));
    mp_buffer_info_t bi, br, bj;
    mp_get_buffer_raise(args[0], &bi, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &br, MP_BUFFER_RW);
    mp_get_buffer_raise(args[2], &bj, MP_BUFFER_RW);
    uint32_t w = (uint32_t) mp_obj_get_int(args[3]);
    uint32_t h = (uint32_t) mp_obj_get_int(args[4]);
    int32_t r = nexusai_skaccel_fft2_real(
        bi.buf, bi.len, br.buf, br.len, bj.buf, bj.len, w, h);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.fft2_real failed"));
    return args[1];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_fft2_real_obj, 5, 5, skaccel_fft2_real);

// _skaccel.ifft2_real(in_re, in_im, out, width, height) -> out
static mp_obj_t skaccel_ifft2_real(size_t n_args, const mp_obj_t *args) {
    if (n_args != 5) mp_raise_TypeError(MP_ERROR_TEXT("expected 5 args"));
    mp_buffer_info_t br, bj, bo;
    mp_get_buffer_raise(args[0], &br, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bj, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bo, MP_BUFFER_RW);
    uint32_t w = (uint32_t) mp_obj_get_int(args[3]);
    uint32_t h = (uint32_t) mp_obj_get_int(args[4]);
    int32_t r = nexusai_skaccel_ifft2_real(
        br.buf, br.len, bj.buf, bj.len, bo.buf, bo.len, w, h);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.ifft2_real failed"));
    return args[2];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_ifft2_real_obj, 5, 5, skaccel_ifft2_real);

// Model persistence (2026-12-13).  The Rust half (kernel/python.rs) has
// existed since the pipeline work of 2026-12-03; these two bindings were
// never written, so `sklearn.load_model(path, signed=True)` raised "signed
// model loading requires NexusAI OS" ON the device and a saved model left no
// audit row.
extern int32_t nexusai_skaccel_read_signed_model(
    const uint8_t *path, uint32_t path_len,
    uint8_t *out_buf, uint32_t out_buf_len, uint32_t *out_len);
extern int32_t nexusai_skaccel_model_saved(const uint8_t *path, uint32_t path_len);

// _skaccel.read_signed_model(path) -> str
// The body is returned only after its detached NXSC signature (`<path>.sig`)
// verified against the ConfigVerify key; every refusal is one RuntimeError
// with no detail, so a script cannot tell a bad signature from a missing file.
static mp_obj_t skaccel_read_signed_model(mp_obj_t path_in) {
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_in, &path_len);
    // -2 = buffer too small.  The kernel caps a model at 8 MiB.
    size_t cap = 256 * 1024;
    for (;;) {
        uint8_t *buf = m_new(uint8_t, cap);
        uint32_t out_len = 0;
        int32_t r = nexusai_skaccel_read_signed_model(
            (const uint8_t *)path, (uint32_t)path_len, buf, (uint32_t)cap, &out_len);
        if (r == 0 && out_len <= cap) {
            mp_obj_t text = mp_obj_new_str((const char *)buf, out_len);
            m_del(uint8_t, buf, cap);
            return text;
        }
        m_del(uint8_t, buf, cap);
        if (r != -2 || cap >= 8 * 1024 * 1024) {
            mp_raise_msg(&mp_type_RuntimeError,
                         MP_ERROR_TEXT("signed model verification failed"));
        }
        cap *= 4;
        if (cap > 8 * 1024 * 1024) cap = 8 * 1024 * 1024;
    }
}
MP_DEFINE_CONST_FUN_OBJ_1(skaccel_read_signed_model_obj, skaccel_read_signed_model);

// _skaccel.model_saved(path) -> None   (audit row for a device-trained model)
static mp_obj_t skaccel_model_saved(mp_obj_t path_in) {
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_in, &path_len);
    (void)nexusai_skaccel_model_saved((const uint8_t *)path, (uint32_t)path_len);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(skaccel_model_saved_obj, skaccel_model_saved);

static const mp_rom_map_elem_t skaccel_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR_read_signed_model), MP_ROM_PTR(&skaccel_read_signed_model_obj) },
    { MP_ROM_QSTR(MP_QSTR_model_saved),       MP_ROM_PTR(&skaccel_model_saved_obj) },
    { MP_ROM_QSTR(MP_QSTR___name__),         MP_ROM_QSTR(MP_QSTR__skaccel) },
    { MP_ROM_QSTR(MP_QSTR_csr_dense_matvec), MP_ROM_PTR(&skaccel_csr_dense_matvec_obj) },
    { MP_ROM_QSTR(MP_QSTR_csr_dense_matmat), MP_ROM_PTR(&skaccel_csr_dense_matmat_obj) },
    { MP_ROM_QSTR(MP_QSTR_coo_to_csr),       MP_ROM_PTR(&skaccel_coo_to_csr_obj) },
    { MP_ROM_QSTR(MP_QSTR_logistic_grad),    MP_ROM_PTR(&skaccel_logistic_grad_obj) },
    { MP_ROM_QSTR(MP_QSTR_tree_best_split),  MP_ROM_PTR(&skaccel_tree_best_split_obj) },
    { MP_ROM_QSTR(MP_QSTR_kmeans_step),      MP_ROM_PTR(&skaccel_kmeans_step_obj) },
    { MP_ROM_QSTR(MP_QSTR_pca_power_iter),   MP_ROM_PTR(&skaccel_pca_power_iter_obj) },
    { MP_ROM_QSTR(MP_QSTR_gauss_blur_u8),    MP_ROM_PTR(&skaccel_gauss_blur_u8_obj) },
    { MP_ROM_QSTR(MP_QSTR_sobel_u8),         MP_ROM_PTR(&skaccel_sobel_u8_obj) },
    { MP_ROM_QSTR(MP_QSTR_otsu_from_hist),   MP_ROM_PTR(&skaccel_otsu_from_hist_obj) },
    { MP_ROM_QSTR(MP_QSTR_warp_bilinear_u8), MP_ROM_PTR(&skaccel_warp_bilinear_u8_obj) },
    { MP_ROM_QSTR(MP_QSTR_canny_nms_hyst),   MP_ROM_PTR(&skaccel_canny_nms_hyst_obj) },
    { MP_ROM_QSTR(MP_QSTR_watershed),        MP_ROM_PTR(&skaccel_watershed_obj) },
    { MP_ROM_QSTR(MP_QSTR_slic_step),        MP_ROM_PTR(&skaccel_slic_step_obj) },
    { MP_ROM_QSTR(MP_QSTR_fft2_real),        MP_ROM_PTR(&skaccel_fft2_real_obj) },
    { MP_ROM_QSTR(MP_QSTR_ifft2_real),       MP_ROM_PTR(&skaccel_ifft2_real_obj) },
};
MP_DEFINE_CONST_DICT(skaccel_module_globals, skaccel_module_globals_table);

const mp_obj_module_t mp_module_skaccel = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&skaccel_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__skaccel, mp_module_skaccel);

// ─────────────────────────────────────────────────────────────────────────────
// _camera — Camera capture and video streaming
// ─────────────────────────────────────────────────────────────────────────────

extern int  nexusai_cam_open(unsigned int w, unsigned int h, unsigned int fps);
extern int  nexusai_cam_open_hdmi(unsigned int w, unsigned int h, unsigned int fps);
extern int  nexusai_cam_open_usb(unsigned int w, unsigned int h, unsigned int fps);
extern int  nexusai_cam_use_usb(int k);
extern int  nexusai_cam_usb_present(unsigned int k);
extern int  nexusai_cam_usb_grab(unsigned int k, unsigned int *w, unsigned int *h);
extern void nexusai_cam_usb_copy(unsigned char *out, unsigned int len);
extern int  nexusai_cam_hdmi_connected(void);
extern int  nexusai_cam_read(unsigned char *out, unsigned int max_bytes,
                             unsigned int *out_w, unsigned int *out_h);
extern void nexusai_cam_close(void);
extern int  nexusai_cam_info(unsigned int *out_w, unsigned int *out_h,
                             unsigned int *out_fps, unsigned int *out_frames,
                             unsigned char *out_backend, unsigned int backend_len);
extern int  nexusai_display_frame(const unsigned char *ptr, unsigned int len,
                                  unsigned int w, unsigned int h);
extern int  nexusai_display_frame_fit(const unsigned char *ptr, unsigned int len,
                                      unsigned int w, unsigned int h, unsigned int fit);
extern int  nexusai_cam_src_info(unsigned int *w, unsigned int *h, unsigned int *fps);
extern int  nexusai_cam_setting(unsigned int which, int value);
extern int  nexusai_cam_stream(unsigned int frames);
extern int  nexusai_stream_mjpeg(const unsigned char *ptr, unsigned int len);
extern int  nexusai_cam_demo_frame(unsigned char *out, unsigned int max_bytes,
                                   unsigned int w, unsigned int h,
                                   unsigned int frame_idx);
extern int  nexusai_demo_stream_open(unsigned int w, unsigned int h, unsigned int fps);
extern int  nexusai_demo_stream_read(unsigned char *out, unsigned int max_bytes);
extern void nexusai_demo_stream_close(void);
extern int  nexusai_demo_stream_blit(unsigned int x, unsigned int y);
extern int  nexusai_stream_worker_has_frames(void);
extern int  nexusai_raw_stream_open(unsigned int w, unsigned int h, unsigned int fps, unsigned int total_bytes);
extern int  nexusai_raw_stream_upload(unsigned int offset, const unsigned char *ptr, unsigned int len);
extern int  nexusai_raw_stream_commit(void);
extern void nexusai_raw_stream_close(void);
extern int  nexusai_raw_stream_blit(unsigned int x, unsigned int y);
extern int  nexusai_mjpeg_stream_open(unsigned int w, unsigned int h, unsigned int fps, unsigned int total_bytes);
extern int  nexusai_mjpeg_demo_stream_open(unsigned int w, unsigned int h, unsigned int fps);
extern int  nexusai_mjpeg_stream_switch_to_demo(unsigned int w, unsigned int h, unsigned int fps);
extern int  nexusai_mjpeg_stream_upload(unsigned int offset, const unsigned char *ptr, unsigned int len);
extern int  nexusai_mjpeg_stream_commit(void);
extern void nexusai_mjpeg_stream_close(void);
extern int  nexusai_mjpeg_stream_blit(unsigned int x, unsigned int y);
extern int  nexusai_demo_stream_dimensions(unsigned int *out_w, unsigned int *out_h);
extern int  nexusai_demo_stream_frame_index(void);
extern unsigned int nexusai_sw_render_cube(unsigned int frames, unsigned int fps);
extern int  nexusai_gpu_3d_probe(void);
extern int  nexusai_gpu_3d_resource_probe(void);
extern int  nexusai_gpu_3d_status(unsigned char *out_feature, unsigned int feature_len,
                                  unsigned int *out_capsets,
                                  unsigned int *out_guest_submit,
                                  unsigned int *out_virgl_capset,
                                  unsigned int *out_virgl_version,
                                  unsigned int *out_virgl_size);

/* OpenGL ES managed context */
extern int  nexusai_gl_init(void);
extern void nexusai_gl_shutdown(void);
extern int  nexusai_gl_is_active(void);
extern void nexusai_gl_clear_color(float r, float g, float b, float a);
extern void nexusai_gl_clear(unsigned int mask);
extern void nexusai_gl_viewport(unsigned int x, unsigned int y, unsigned int w, unsigned int h);
extern int  nexusai_gl_draw_arrays(unsigned int mode, const float *vert_ptr, unsigned int vert_floats);
extern void nexusai_gl_swap_buffers(void);
extern unsigned int nexusai_gl_get_width(void);
extern unsigned int nexusai_gl_get_height(void);

/* camera.open(width, height, fps) → True, or raises ValueError */
static mp_obj_t camera_open(mp_obj_t w_obj, mp_obj_t h_obj, mp_obj_t fps_obj) {
    int rc = nexusai_cam_open(
        (unsigned int)mp_obj_get_int(w_obj),
        (unsigned int)mp_obj_get_int(h_obj),
        (unsigned int)mp_obj_get_int(fps_obj)
    );
    if (rc != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("camera: resolution too large or invalid"));
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_3(camera_open_obj, camera_open);

/* camera.open_hdmi(width, height, fps) → True, or raises OSError(ENODEV) */
static mp_obj_t camera_open_hdmi(mp_obj_t w_obj, mp_obj_t h_obj, mp_obj_t fps_obj) {
    int rc = nexusai_cam_open_hdmi(
        (unsigned int)mp_obj_get_int(w_obj),
        (unsigned int)mp_obj_get_int(h_obj),
        (unsigned int)mp_obj_get_int(fps_obj)
    );
    if (rc != 0) {
        mp_raise_OSError(MP_ENODEV);
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_3(camera_open_hdmi_obj, camera_open_hdmi);

/* camera.open_usb(width, height, fps) → True, or raises OSError(ENODEV) */
static mp_obj_t camera_open_usb(mp_obj_t w_obj, mp_obj_t h_obj, mp_obj_t fps_obj) {
    int rc = nexusai_cam_open_usb(
        (unsigned int)mp_obj_get_int(w_obj),
        (unsigned int)mp_obj_get_int(h_obj),
        (unsigned int)mp_obj_get_int(fps_obj)
    );
    if (rc != 0) {
        mp_raise_OSError(MP_ENODEV);
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_3(camera_open_usb_obj, camera_open_usb);

/* camera.use_usb(k) → True; k = 0 or 1 pins the USB camera, a negative k is
 * automatic.  Raises OSError(ENODEV) when no camera is there. */
static mp_obj_t camera_use_usb(mp_obj_t k_obj) {
    if (nexusai_cam_use_usb((int)mp_obj_get_int(k_obj)) != 0) {
        mp_raise_OSError(MP_ENODEV);
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_1(camera_use_usb_obj, camera_use_usb);

/* camera.usb_present(k) → bool */
static mp_obj_t camera_usb_present(mp_obj_t k_obj) {
    mp_int_t k = mp_obj_get_int(k_obj);
    return mp_obj_new_bool(k >= 0 && nexusai_cam_usb_present((unsigned int)k) != 0);
}
MP_DEFINE_CONST_FUN_OBJ_1(camera_usb_present_obj, camera_usb_present);

/* camera.read_usb(k) → (bytes, width, height) for a NEW frame of USB camera
 * k, or None when it has none yet.  Raises OSError(ENODEV) when camera k is
 * not connected.  Does not change the selected camera. */
static mp_obj_t camera_read_usb(mp_obj_t k_obj) {
    mp_int_t k = mp_obj_get_int(k_obj);
    unsigned int w = 0, h = 0;
    int len = k < 0 ? -1 : nexusai_cam_usb_grab((unsigned int)k, &w, &h);
    if (len < 0) { mp_raise_OSError(MP_ENODEV); }
    if (len == 0) { return mp_const_none; }
    vstr_t vstr;
    vstr_init_len(&vstr, (size_t)len);
    nexusai_cam_usb_copy((unsigned char *)vstr.buf, (unsigned int)len);
    mp_obj_t items[3] = {
        mp_obj_new_bytes_from_vstr(&vstr),
        mp_obj_new_int_from_uint(w),
        mp_obj_new_int_from_uint(h),
    };
    return mp_obj_new_tuple(3, items);
}
MP_DEFINE_CONST_FUN_OBJ_1(camera_read_usb_obj, camera_read_usb);

/* camera.src_info() -> (width, height, fps) of the source behind the open
 * camera (the HDMI input's own size when frames are scaled), or raises
 * OSError(ENODEV) when no camera is open (2026-12-17). */
static mp_obj_t camera_src_info(void) {
    unsigned int w = 0, h = 0, fps = 0;
    if (nexusai_cam_src_info(&w, &h, &fps) != 0) {
        mp_raise_OSError(MP_ENODEV);
    }
    mp_obj_t items[3] = {
        mp_obj_new_int_from_uint(w),
        mp_obj_new_int_from_uint(h),
        mp_obj_new_int_from_uint(fps),
    };
    return mp_obj_new_tuple(3, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_src_info_obj, camera_src_info);

/* camera.setting(which, value) -> int: the console's RAM-only camera
 * settings (0 fit: 0 contain / 1 cover / 2 stretch, 1 follow, 2 direct);
 * value < 0 only reads.  Raises ValueError for an unknown setting or value,
 * OSError(EPERM) for a change by a script acting for the agent (2026-12-17). */
static mp_obj_t camera_setting(mp_obj_t which_obj, mp_obj_t value_obj) {
    mp_int_t which = mp_obj_get_int(which_obj);
    int rc = which < 0 ? -1
        : nexusai_cam_setting((unsigned int)which, (int)mp_obj_get_int(value_obj));
    if (rc == -2) {
        /* a change asked by a script acting for the agent */
        mp_raise_OSError(MP_EPERM);
    }
    if (rc < 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("camera setting: unknown setting or value"));
    }
    return mp_obj_new_int(rc);
}
MP_DEFINE_CONST_FUN_OBJ_2(camera_setting_obj, camera_setting);

/* camera.stream(frames) -> frames shown: the console's `camera stream`
 * loop (blocks; `q` or Ctrl-C at the console ends it).  Raises
 * OSError(ENODEV) when no camera is open (2026-12-17). */
static mp_obj_t camera_stream(mp_obj_t frames_obj) {
    mp_int_t frames = mp_obj_get_int(frames_obj);
    if (frames < 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("frames must be >= 0"));
    }
    int n = nexusai_cam_stream((unsigned int)frames);
    if (n < 0) {
        mp_raise_OSError(MP_ENODEV);
    }
    return mp_obj_new_int(n);
}
MP_DEFINE_CONST_FUN_OBJ_1(camera_stream_obj, camera_stream);

/* camera.hdmi_connected() -> bool */
static mp_obj_t camera_hdmi_connected(void) {
    return mp_obj_new_bool(nexusai_cam_hdmi_connected() != 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_hdmi_connected_obj, camera_hdmi_connected);

/* camera.read() → bytes (packed RGB888), raises OSError(ENODEV) if not open */
static mp_obj_t camera_read(void) {
    /* Query current frame dimensions from the Rust side */
    unsigned int w = 0, h = 0, fps = 0, frames = 0;
    unsigned char bname[32];
    if (nexusai_cam_info(&w, &h, &fps, &frames, bname, 32) != 0) {
        mp_raise_OSError(MP_ENODEV);
    }
    unsigned int frame_bytes = w * h * 3u;
    if (frame_bytes == 0) { mp_raise_OSError(MP_ENODEV); }

    vstr_t vstr;
    vstr_init_len(&vstr, frame_bytes);
    unsigned int out_w = 0, out_h = 0;
    int written = nexusai_cam_read(
        (unsigned char *)vstr.buf, frame_bytes, &out_w, &out_h
    );
    if (written <= 0) { vstr_clear(&vstr); mp_raise_OSError(MP_ENODEV); }
    vstr.len = (size_t)written;
    return mp_obj_new_bytes_from_vstr(&vstr);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_read_obj, camera_read);

/* camera.close() → None */
static mp_obj_t camera_close(void) {
    nexusai_cam_close();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_close_obj, camera_close);

/* camera.info() → {'width':…, 'height':…, 'fps':…, 'frames':…, 'backend':…}
   Raises OSError(ENODEV) if camera is not open. */
static mp_obj_t camera_info_fn(void) {
    unsigned int w = 0, h = 0, fps = 0, frames = 0;
    unsigned char bname[64] = "none";
    if (nexusai_cam_info(&w, &h, &fps, &frames, bname, 64) != 0) {
        mp_raise_OSError(MP_ENODEV);
    }
    mp_obj_t d = mp_obj_new_dict(5);
    mp_obj_dict_store(d, MP_OBJ_NEW_QSTR(MP_QSTR_cam_width),   mp_obj_new_int(w));
    mp_obj_dict_store(d, MP_OBJ_NEW_QSTR(MP_QSTR_cam_height),  mp_obj_new_int(h));
    mp_obj_dict_store(d, MP_OBJ_NEW_QSTR(MP_QSTR_cam_fps),     mp_obj_new_int(fps));
    mp_obj_dict_store(d, MP_OBJ_NEW_QSTR(MP_QSTR_cam_frames),  mp_obj_new_int(frames));
    mp_obj_dict_store(d, MP_OBJ_NEW_QSTR(MP_QSTR_cam_backend),
                      mp_obj_new_str((const char *)bname, strlen((const char *)bname)));
    return d;
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_info_obj, camera_info_fn);

/* camera.display_frame(data_bytes, width, height) → None
   Blits a packed RGB888 buffer to the centre of the screen. */
static mp_obj_t camera_display_frame(mp_obj_t data_obj, mp_obj_t w_obj, mp_obj_t h_obj) {
    mp_buffer_info_t buf;
    mp_get_buffer_raise(data_obj, &buf, MP_BUFFER_READ);
    int rc = nexusai_display_frame(
        (const unsigned char *)buf.buf,
        (unsigned int)buf.len,
        (unsigned int)mp_obj_get_int(w_obj),
        (unsigned int)mp_obj_get_int(h_obj)
    );
    if (rc != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("display_frame: buffer too small for w*h*3"));
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_3(camera_display_frame_obj, camera_display_frame);

/* camera.display_frame_fit(data, w, h, fit) -> None: the frame on the whole
 * screen placed by fit (0 contain, 1 cover, 2 stretch), 2026-12-17. */
static mp_obj_t camera_display_frame_fit(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    mp_buffer_info_t buf;
    mp_get_buffer_raise(args[0], &buf, MP_BUFFER_READ);
    mp_int_t w = mp_obj_get_int(args[1]);
    mp_int_t h = mp_obj_get_int(args[2]);
    mp_int_t fit = mp_obj_get_int(args[3]);
    if (w < 0 || h < 0 || fit < 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("display_frame_fit: negative argument"));
    }
    int rc = nexusai_display_frame_fit((const unsigned char *)buf.buf,
                                       (unsigned int)buf.len, (unsigned int)w,
                                       (unsigned int)h, (unsigned int)fit);
    if (rc == -1) {
        mp_raise_ValueError(MP_ERROR_TEXT("display_frame_fit: buffer too small for w*h*3"));
    }
    if (rc != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("display_frame_fit: bad fit or empty picture"));
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(camera_display_frame_fit_obj, 4, 4, camera_display_frame_fit);

/* camera.stream_mjpeg(data_bytes) → int (frames shown)
   Iterates a raw MJPEG stream and streams each JPEG frame to the display. */
static mp_obj_t camera_stream_mjpeg(mp_obj_t data_obj) {
    mp_buffer_info_t buf;
    mp_get_buffer_raise(data_obj, &buf, MP_BUFFER_READ);
    int n = nexusai_stream_mjpeg(
        (const unsigned char *)buf.buf,
        (unsigned int)buf.len
    );
    return mp_obj_new_int(n < 0 ? 0 : n);
}
MP_DEFINE_CONST_FUN_OBJ_1(camera_stream_mjpeg_obj, camera_stream_mjpeg);

/* camera.demo_frame(width, height, frame_idx) -> bytes (packed RGB888)
   Generates a synthetic demo frame natively to avoid Python pixel loops. */
static mp_obj_t camera_demo_frame(mp_obj_t w_obj, mp_obj_t h_obj, mp_obj_t frame_idx_obj) {
    unsigned int w = (unsigned int)mp_obj_get_int(w_obj);
    unsigned int h = (unsigned int)mp_obj_get_int(h_obj);
    unsigned int frame_idx = (unsigned int)mp_obj_get_int(frame_idx_obj);
    if (w == 0 || h == 0 || w > 640u || h > 480u) {
        mp_raise_ValueError(MP_ERROR_TEXT("demo_frame: invalid size"));
    }
    unsigned int frame_bytes = w * h * 3u;
    if (frame_bytes == 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("demo_frame: invalid size"));
    }

    vstr_t vstr;
    vstr_init_len(&vstr, frame_bytes);
    int written = nexusai_cam_demo_frame(
        (unsigned char *)vstr.buf,
        frame_bytes,
        w,
        h,
        frame_idx
    );
    if (written <= 0) {
        vstr_clear(&vstr);
        mp_raise_ValueError(MP_ERROR_TEXT("demo_frame: failed"));
    }
    vstr.len = (size_t)written;
    return mp_obj_new_bytes_from_vstr(&vstr);
}
MP_DEFINE_CONST_FUN_OBJ_3(camera_demo_frame_obj, camera_demo_frame);

static mp_obj_t camera_demo_stream_open(mp_obj_t w_obj, mp_obj_t h_obj, mp_obj_t fps_obj) {
    unsigned int w = (unsigned int)mp_obj_get_int(w_obj);
    unsigned int h = (unsigned int)mp_obj_get_int(h_obj);
    unsigned int fps = (unsigned int)mp_obj_get_int(fps_obj);
    if (w == 0 || h == 0 || w > 640u || h > 480u || fps == 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("demo_stream_open: invalid size or fps"));
    }
    int rc = nexusai_demo_stream_open(
        w,
        h,
        fps
    );
    if (rc != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("demo_stream_open: invalid size or fps"));
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_3(camera_demo_stream_open_obj, camera_demo_stream_open);

static mp_obj_t camera_demo_stream_read(mp_obj_t max_bytes_obj) {
    unsigned int max_bytes = (unsigned int)mp_obj_get_int(max_bytes_obj);
    if (max_bytes == 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("demo_stream_read: invalid size"));
    }
    vstr_t vstr;
    vstr_init_len(&vstr, max_bytes);
    int written = nexusai_demo_stream_read((unsigned char *)vstr.buf, max_bytes);
    if (written <= 0) {
        vstr_clear(&vstr);
        return mp_const_none;
    }
    vstr.len = (size_t)written;
    return mp_obj_new_bytes_from_vstr(&vstr);
}
MP_DEFINE_CONST_FUN_OBJ_1(camera_demo_stream_read_obj, camera_demo_stream_read);

static mp_obj_t camera_demo_stream_close(void) {
    nexusai_demo_stream_close();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_demo_stream_close_obj, camera_demo_stream_close);

static mp_obj_t camera_demo_stream_blit(mp_obj_t x_obj, mp_obj_t y_obj) {
    int rc = nexusai_demo_stream_blit(
        (unsigned int)mp_obj_get_int(x_obj),
        (unsigned int)mp_obj_get_int(y_obj)
    );
    return mp_obj_new_bool(rc != 0);
}
MP_DEFINE_CONST_FUN_OBJ_2(camera_demo_stream_blit_obj, camera_demo_stream_blit);

static mp_obj_t camera_stream_worker_has_frames(void) {
    return mp_obj_new_bool(nexusai_stream_worker_has_frames() != 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_stream_worker_has_frames_obj, camera_stream_worker_has_frames);

static mp_obj_t camera_raw_stream_open(size_t n_args, const mp_obj_t *args) {
    int rc = nexusai_raw_stream_open(
        (unsigned int)mp_obj_get_int(args[0]),
        (unsigned int)mp_obj_get_int(args[1]),
        (unsigned int)mp_obj_get_int(args[2]),
        (unsigned int)mp_obj_get_int(args[3])
    );
    if (rc != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("raw_stream_open: invalid size or data"));
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(camera_raw_stream_open_obj, 4, 4, camera_raw_stream_open);

static mp_obj_t camera_raw_stream_upload(mp_obj_t offset_obj, mp_obj_t data_obj) {
    mp_buffer_info_t buf;
    mp_get_buffer_raise(data_obj, &buf, MP_BUFFER_READ);
    int written = nexusai_raw_stream_upload(
        (unsigned int)mp_obj_get_int(offset_obj),
        (const unsigned char *)buf.buf,
        (unsigned int)buf.len
    );
    if (written <= 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("raw_stream_upload: failed"));
    }
    return mp_obj_new_int(written);
}
MP_DEFINE_CONST_FUN_OBJ_2(camera_raw_stream_upload_obj, camera_raw_stream_upload);

static mp_obj_t camera_raw_stream_commit(void) {
    int rc = nexusai_raw_stream_commit();
    return mp_obj_new_bool(rc == 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_raw_stream_commit_obj, camera_raw_stream_commit);

static mp_obj_t camera_raw_stream_close(void) {
    nexusai_raw_stream_close();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_raw_stream_close_obj, camera_raw_stream_close);

static mp_obj_t camera_raw_stream_blit(mp_obj_t x_obj, mp_obj_t y_obj) {
    int rc = nexusai_raw_stream_blit(
        (unsigned int)mp_obj_get_int(x_obj),
        (unsigned int)mp_obj_get_int(y_obj)
    );
    return mp_obj_new_bool(rc != 0);
}
MP_DEFINE_CONST_FUN_OBJ_2(camera_raw_stream_blit_obj, camera_raw_stream_blit);

static mp_obj_t camera_mjpeg_stream_open(size_t n_args, const mp_obj_t *args) {
    int rc = nexusai_mjpeg_stream_open(
        (unsigned int)mp_obj_get_int(args[0]),
        (unsigned int)mp_obj_get_int(args[1]),
        (unsigned int)mp_obj_get_int(args[2]),
        (unsigned int)mp_obj_get_int(args[3])
    );
    if (rc != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("mjpeg_stream_open: invalid size or data"));
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(camera_mjpeg_stream_open_obj, 4, 4, camera_mjpeg_stream_open);

static mp_obj_t camera_mjpeg_demo_stream_open(mp_obj_t w_obj, mp_obj_t h_obj, mp_obj_t fps_obj) {
    unsigned int w = (unsigned int)mp_obj_get_int(w_obj);
    unsigned int h = (unsigned int)mp_obj_get_int(h_obj);
    unsigned int fps = (unsigned int)mp_obj_get_int(fps_obj);
    if (w == 0 || h == 0 || w > 640u || h > 480u || fps == 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("mjpeg_demo_stream_open: invalid size or fps"));
    }
    int rc = nexusai_mjpeg_demo_stream_open(
        w,
        h,
        fps
    );
    if (rc != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("mjpeg_demo_stream_open: invalid size or fps"));
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_3(camera_mjpeg_demo_stream_open_obj, camera_mjpeg_demo_stream_open);

static mp_obj_t camera_mjpeg_stream_upload(mp_obj_t offset_obj, mp_obj_t data_obj) {
    mp_buffer_info_t buf;
    mp_get_buffer_raise(data_obj, &buf, MP_BUFFER_READ);
    int written = nexusai_mjpeg_stream_upload(
        (unsigned int)mp_obj_get_int(offset_obj),
        (const unsigned char *)buf.buf,
        (unsigned int)buf.len
    );
    if (written <= 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("mjpeg_stream_upload: failed"));
    }
    return mp_obj_new_int(written);
}
MP_DEFINE_CONST_FUN_OBJ_2(camera_mjpeg_stream_upload_obj, camera_mjpeg_stream_upload);

static mp_obj_t camera_mjpeg_stream_commit(void) {
    int rc = nexusai_mjpeg_stream_commit();
    return mp_obj_new_bool(rc == 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_mjpeg_stream_commit_obj, camera_mjpeg_stream_commit);

static mp_obj_t camera_mjpeg_stream_close(void) {
    nexusai_mjpeg_stream_close();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_mjpeg_stream_close_obj, camera_mjpeg_stream_close);

static mp_obj_t camera_mjpeg_stream_switch_to_demo(mp_obj_t w_obj, mp_obj_t h_obj, mp_obj_t fps_obj) {
    int rc = nexusai_mjpeg_stream_switch_to_demo(
        (unsigned int)mp_obj_get_int(w_obj),
        (unsigned int)mp_obj_get_int(h_obj),
        (unsigned int)mp_obj_get_int(fps_obj)
    );
    if (rc != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("mjpeg_stream_switch_to_demo: invalid size or fps"));
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_3(camera_mjpeg_stream_switch_to_demo_obj, camera_mjpeg_stream_switch_to_demo);

static mp_obj_t camera_mjpeg_stream_blit(mp_obj_t x_obj, mp_obj_t y_obj) {
    int rc = nexusai_mjpeg_stream_blit(
        (unsigned int)mp_obj_get_int(x_obj),
        (unsigned int)mp_obj_get_int(y_obj)
    );
    return mp_obj_new_bool(rc != 0);
}
MP_DEFINE_CONST_FUN_OBJ_2(camera_mjpeg_stream_blit_obj, camera_mjpeg_stream_blit);

/* _camera.demo_stream_info() → (width, height) or None if no stream active */
static mp_obj_t camera_demo_stream_info(void) {
    unsigned int w = 0, h = 0;
    if (nexusai_demo_stream_dimensions(&w, &h) != 0) {
        return mp_const_none;
    }
    mp_obj_t items[2] = { mp_obj_new_int(w), mp_obj_new_int(h) };
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_demo_stream_info_obj, camera_demo_stream_info);

/* _camera.demo_stream_frame_index() -> int or None if no stream active */
static mp_obj_t camera_demo_stream_frame_index(void) {
    int frame_index = nexusai_demo_stream_frame_index();
    if (frame_index < 0) {
        return mp_const_none;
    }
    return mp_obj_new_int(frame_index);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_demo_stream_frame_index_obj, camera_demo_stream_frame_index);

/* _camera.sw_render_cube(frames=30, fps=30) -> int  — render software 3D cube */
static mp_obj_t camera_sw_render_cube(mp_uint_t n_args, const mp_obj_t *args) {
    unsigned int frames = (n_args >= 1) ? (unsigned int)mp_obj_get_int(args[0]) : 30;
    unsigned int fps    = (n_args >= 2) ? (unsigned int)mp_obj_get_int(args[1]) : 30;
    return mp_obj_new_int(nexusai_sw_render_cube(frames, fps));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(camera_sw_render_cube_obj, 0, 2, camera_sw_render_cube);

/* _camera.gpu_3d_probe() -> bool */
static mp_obj_t camera_gpu_3d_probe(void) {
    return mp_obj_new_bool(nexusai_gpu_3d_probe() != 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_gpu_3d_probe_obj, camera_gpu_3d_probe);

/* _camera.gpu_3d_resource_probe() -> bool */
static mp_obj_t camera_gpu_3d_resource_probe(void) {
    return mp_obj_new_bool(nexusai_gpu_3d_resource_probe() != 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_gpu_3d_resource_probe_obj, camera_gpu_3d_resource_probe);

/* _camera.gpu_3d_status() -> (feature, capsets, guest_submit, virgl_capset, virgl_version, virgl_size) */
static mp_obj_t camera_gpu_3d_status(void) {
    unsigned char feature[32] = "unavailable";
    unsigned int capsets = 0;
    unsigned int guest_submit = 0;
    unsigned int virgl_capset = 0;
    unsigned int virgl_version = 0;
    unsigned int virgl_size = 0;

    int rc = nexusai_gpu_3d_status(
        feature,
        sizeof(feature),
        &capsets,
        &guest_submit,
        &virgl_capset,
        &virgl_version,
        &virgl_size
    );
    if (rc != 0) {
        mp_raise_OSError(MP_EIO);
    }

    mp_obj_t items[6] = {
        mp_obj_new_str((const char *)feature, strlen((const char *)feature)),
        mp_obj_new_int(capsets),
        mp_obj_new_bool(guest_submit != 0),
        mp_obj_new_int(virgl_capset),
        mp_obj_new_int(virgl_version),
        mp_obj_new_int(virgl_size),
    };
    return mp_obj_new_tuple(6, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_gpu_3d_status_obj, camera_gpu_3d_status);

/* ─── OpenGL ES managed context ─── */

static mp_obj_t camera_gl_init(void) {
    int rc = nexusai_gl_init();
    if (rc < 0) {
        mp_raise_msg_varg(&mp_type_OSError, MP_ERROR_TEXT("gl_init failed (%d)"), rc);
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_gl_init_obj, camera_gl_init);

static mp_obj_t camera_gl_shutdown(void) {
    nexusai_gl_shutdown();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_gl_shutdown_obj, camera_gl_shutdown);

static mp_obj_t camera_gl_is_active(void) {
    return mp_obj_new_bool(nexusai_gl_is_active());
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_gl_is_active_obj, camera_gl_is_active);

static mp_obj_t camera_gl_clear_color(size_t n_args, const mp_obj_t *args) {
    float r = mp_obj_get_float_to_f(args[0]);
    float g = mp_obj_get_float_to_f(args[1]);
    float b = mp_obj_get_float_to_f(args[2]);
    float a = mp_obj_get_float_to_f(args[3]);
    nexusai_gl_clear_color(r, g, b, a);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(camera_gl_clear_color_obj, 4, 4, camera_gl_clear_color);

static mp_obj_t camera_gl_clear(mp_obj_t mask_obj) {
    nexusai_gl_clear((unsigned int)mp_obj_get_int(mask_obj));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(camera_gl_clear_obj, camera_gl_clear);

static mp_obj_t camera_gl_viewport(size_t n_args, const mp_obj_t *args) {
    nexusai_gl_viewport(
        (unsigned int)mp_obj_get_int(args[0]),
        (unsigned int)mp_obj_get_int(args[1]),
        (unsigned int)mp_obj_get_int(args[2]),
        (unsigned int)mp_obj_get_int(args[3])
    );
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(camera_gl_viewport_obj, 4, 4, camera_gl_viewport);

static mp_obj_t camera_gl_draw_arrays(mp_obj_t mode_obj, mp_obj_t data_obj) {
    mp_buffer_info_t bufinfo;
    mp_get_buffer_raise(data_obj, &bufinfo, MP_BUFFER_READ);
    unsigned int n_floats = bufinfo.len / sizeof(float);
    int rc = nexusai_gl_draw_arrays(
        (unsigned int)mp_obj_get_int(mode_obj),
        (const float *)bufinfo.buf,
        n_floats
    );
    if (rc < 0) {
        mp_raise_msg_varg(&mp_type_OSError, MP_ERROR_TEXT("gl_draw_arrays failed (%d)"), rc);
    }
    return mp_obj_new_int(rc);
}
MP_DEFINE_CONST_FUN_OBJ_2(camera_gl_draw_arrays_obj, camera_gl_draw_arrays);

static mp_obj_t camera_gl_swap_buffers(void) {
    nexusai_gl_swap_buffers();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_gl_swap_buffers_obj, camera_gl_swap_buffers);

static mp_obj_t camera_gl_get_size(void) {
    mp_obj_t items[2] = {
        mp_obj_new_int(nexusai_gl_get_width()),
        mp_obj_new_int(nexusai_gl_get_height()),
    };
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(camera_gl_get_size_obj, camera_gl_get_size);

static const mp_rom_map_elem_t camera_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),     MP_ROM_QSTR(MP_QSTR__camera)           },
    { MP_ROM_QSTR(MP_QSTR_open),         MP_ROM_PTR(&camera_open_obj)           },
    { MP_ROM_QSTR(MP_QSTR_open_hdmi),    MP_ROM_PTR(&camera_open_hdmi_obj)      },
    { MP_ROM_QSTR(MP_QSTR_open_usb),     MP_ROM_PTR(&camera_open_usb_obj)       },
    { MP_ROM_QSTR(MP_QSTR_use_usb),      MP_ROM_PTR(&camera_use_usb_obj)        },
    { MP_ROM_QSTR(MP_QSTR_usb_present),  MP_ROM_PTR(&camera_usb_present_obj)    },
    { MP_ROM_QSTR(MP_QSTR_read_usb),     MP_ROM_PTR(&camera_read_usb_obj)       },
    { MP_ROM_QSTR(MP_QSTR_hdmi_connected), MP_ROM_PTR(&camera_hdmi_connected_obj) },
    { MP_ROM_QSTR(MP_QSTR_src_info),     MP_ROM_PTR(&camera_src_info_obj)       },
    { MP_ROM_QSTR(MP_QSTR_setting),      MP_ROM_PTR(&camera_setting_obj)        },
    { MP_ROM_QSTR(MP_QSTR_stream),       MP_ROM_PTR(&camera_stream_obj)         },
    { MP_ROM_QSTR(MP_QSTR_display_frame_fit), MP_ROM_PTR(&camera_display_frame_fit_obj) },
    { MP_ROM_QSTR(MP_QSTR_read),         MP_ROM_PTR(&camera_read_obj)           },
    { MP_ROM_QSTR(MP_QSTR_close),        MP_ROM_PTR(&camera_close_obj)          },
    { MP_ROM_QSTR(MP_QSTR_info),         MP_ROM_PTR(&camera_info_obj)           },
    { MP_ROM_QSTR(MP_QSTR_display_frame),MP_ROM_PTR(&camera_display_frame_obj)  },
    { MP_ROM_QSTR(MP_QSTR_stream_mjpeg), MP_ROM_PTR(&camera_stream_mjpeg_obj)   },
    { MP_ROM_QSTR(MP_QSTR_demo_frame),   MP_ROM_PTR(&camera_demo_frame_obj)     },
    { MP_ROM_QSTR(MP_QSTR_demo_stream_open),  MP_ROM_PTR(&camera_demo_stream_open_obj)  },
    { MP_ROM_QSTR(MP_QSTR_demo_stream_read),  MP_ROM_PTR(&camera_demo_stream_read_obj)  },
    { MP_ROM_QSTR(MP_QSTR_demo_stream_close), MP_ROM_PTR(&camera_demo_stream_close_obj) },
    { MP_ROM_QSTR(MP_QSTR_demo_stream_blit),  MP_ROM_PTR(&camera_demo_stream_blit_obj)  },
    { MP_ROM_QSTR(MP_QSTR_stream_worker_has_frames), MP_ROM_PTR(&camera_stream_worker_has_frames_obj) },
    { MP_ROM_QSTR(MP_QSTR_raw_stream_open),   MP_ROM_PTR(&camera_raw_stream_open_obj)   },
    { MP_ROM_QSTR(MP_QSTR_raw_stream_upload), MP_ROM_PTR(&camera_raw_stream_upload_obj) },
    { MP_ROM_QSTR(MP_QSTR_raw_stream_commit), MP_ROM_PTR(&camera_raw_stream_commit_obj) },
    { MP_ROM_QSTR(MP_QSTR_raw_stream_close),  MP_ROM_PTR(&camera_raw_stream_close_obj)  },
    { MP_ROM_QSTR(MP_QSTR_raw_stream_blit),   MP_ROM_PTR(&camera_raw_stream_blit_obj)   },
    { MP_ROM_QSTR(MP_QSTR_mjpeg_stream_open),   MP_ROM_PTR(&camera_mjpeg_stream_open_obj)   },
    { MP_ROM_QSTR(MP_QSTR_mjpeg_demo_stream_open), MP_ROM_PTR(&camera_mjpeg_demo_stream_open_obj) },
    { MP_ROM_QSTR(MP_QSTR_mjpeg_stream_switch_to_demo), MP_ROM_PTR(&camera_mjpeg_stream_switch_to_demo_obj) },
    { MP_ROM_QSTR(MP_QSTR_mjpeg_stream_upload), MP_ROM_PTR(&camera_mjpeg_stream_upload_obj) },
    { MP_ROM_QSTR(MP_QSTR_mjpeg_stream_commit), MP_ROM_PTR(&camera_mjpeg_stream_commit_obj) },
    { MP_ROM_QSTR(MP_QSTR_mjpeg_stream_close),  MP_ROM_PTR(&camera_mjpeg_stream_close_obj)  },
    { MP_ROM_QSTR(MP_QSTR_mjpeg_stream_blit),   MP_ROM_PTR(&camera_mjpeg_stream_blit_obj)   },
    { MP_ROM_QSTR(MP_QSTR_demo_stream_info),   MP_ROM_PTR(&camera_demo_stream_info_obj)    },
    { MP_ROM_QSTR(MP_QSTR_demo_stream_frame_index), MP_ROM_PTR(&camera_demo_stream_frame_index_obj) },
    { MP_ROM_QSTR(MP_QSTR_sw_render_cube), MP_ROM_PTR(&camera_sw_render_cube_obj) },
    { MP_ROM_QSTR(MP_QSTR_gpu_3d_probe), MP_ROM_PTR(&camera_gpu_3d_probe_obj) },
    { MP_ROM_QSTR(MP_QSTR_gpu_3d_resource_probe), MP_ROM_PTR(&camera_gpu_3d_resource_probe_obj) },
    { MP_ROM_QSTR(MP_QSTR_gpu_3d_status), MP_ROM_PTR(&camera_gpu_3d_status_obj) },
    { MP_ROM_QSTR(MP_QSTR_gl_init),         MP_ROM_PTR(&camera_gl_init_obj)         },
    { MP_ROM_QSTR(MP_QSTR_gl_shutdown),      MP_ROM_PTR(&camera_gl_shutdown_obj)      },
    { MP_ROM_QSTR(MP_QSTR_gl_is_active),     MP_ROM_PTR(&camera_gl_is_active_obj)     },
    { MP_ROM_QSTR(MP_QSTR_gl_clear_color),   MP_ROM_PTR(&camera_gl_clear_color_obj)   },
    { MP_ROM_QSTR(MP_QSTR_gl_clear),         MP_ROM_PTR(&camera_gl_clear_obj)         },
    { MP_ROM_QSTR(MP_QSTR_gl_viewport),      MP_ROM_PTR(&camera_gl_viewport_obj)      },
    { MP_ROM_QSTR(MP_QSTR_gl_draw_arrays),   MP_ROM_PTR(&camera_gl_draw_arrays_obj)   },
    { MP_ROM_QSTR(MP_QSTR_gl_swap_buffers),  MP_ROM_PTR(&camera_gl_swap_buffers_obj)  },
    { MP_ROM_QSTR(MP_QSTR_gl_get_size),      MP_ROM_PTR(&camera_gl_get_size_obj)      },
};
MP_DEFINE_CONST_DICT(camera_module_globals, camera_module_globals_table);

const mp_obj_module_t mp_module_camera = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&camera_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__camera, mp_module_camera);

// ─────────────────────────────────────────────────────────────────────────────
// _display — screen size, HDMI output modes (2026-12-17)
// ─────────────────────────────────────────────────────────────────────────────

extern int nexusai_disp_info(unsigned int *out);
extern int nexusai_disp_modes(unsigned int *link, unsigned int *rows, unsigned int max_rows);
extern int nexusai_disp_policy(unsigned char *out, unsigned int cap);
extern int nexusai_disp_set_mode(const unsigned char *text, unsigned int len);

/* _display.info() -> (width, height, refresh_hz, generation) */
static mp_obj_t display_info(void) {
    unsigned int v[4] = {0, 0, 0, 0};
    nexusai_disp_info(v);
    mp_obj_t items[4] = {
        mp_obj_new_int_from_uint(v[0]),
        mp_obj_new_int_from_uint(v[1]),
        mp_obj_new_int_from_uint(v[2]),
        mp_obj_new_int_from_uint(v[3]),
    };
    return mp_obj_new_tuple(4, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(display_info_obj, display_info);

/* _display.modes() -> ((version, max_pixclk_khz, scrambling),
 *                      [(w, h, hz, pixclk_khz, vic, usable, flags), ...])
 * OSError(ENODEV) without a native HDMI output, OSError(EIO) when the
 * monitor's EDID did not answer. */
static mp_obj_t display_modes(void) {
    unsigned int link[3] = {0, 0, 0};
    int n = nexusai_disp_modes(link, nx_native_buf.display_rows, NEXUSAI_DISP_MAX_MODES);
    if (n == -1) {
        mp_raise_OSError(MP_ENODEV);
    }
    if (n < 0) {
        mp_raise_OSError(MP_EIO);
    }
    mp_obj_t lk[3] = {
        mp_obj_new_int_from_uint(link[0]),
        mp_obj_new_int_from_uint(link[1]),
        mp_obj_new_int_from_uint(link[2]),
    };
    mp_obj_t list = mp_obj_new_list(0, NULL);
    for (int i = 0; i < n; i++) {
        mp_obj_t r[7];
        for (int k = 0; k < 7; k++) {
            r[k] = mp_obj_new_int_from_uint(nx_native_buf.display_rows[i * 7 + k]);
        }
        mp_obj_list_append(list, mp_obj_new_tuple(7, r));
    }
    mp_obj_t out[2] = { mp_obj_new_tuple(3, lk), list };
    return mp_obj_new_tuple(2, out);
}
MP_DEFINE_CONST_FUN_OBJ_0(display_modes_obj, display_modes);

/* _display.policy() -> str, OSError(ENODEV) without a native HDMI output */
static mp_obj_t display_policy(void) {
    unsigned char txt[32];
    int n = nexusai_disp_policy(txt, sizeof(txt));
    if (n < 0) {
        mp_raise_OSError(MP_ENODEV);
    }
    return mp_obj_new_str((const char *)txt, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_0(display_policy_obj, display_policy);

/* _display.set_mode(policy) -> True.  ValueError: not a policy;
 * OSError(EIO): the re-probe failed (previous mode kept); OSError(EPERM):
 * refused for a script acting for the agent; OSError(ENODEV): no native
 * HDMI output. */
static mp_obj_t display_set_mode(mp_obj_t policy_obj) {
    size_t len = 0;
    const char *p = mp_obj_str_get_data(policy_obj, &len);
    int rc = nexusai_disp_set_mode((const unsigned char *)p, (unsigned int)len);
    switch (rc) {
        case 0: return mp_const_true;
        case -2: mp_raise_ValueError(MP_ERROR_TEXT("not a mode policy: max, preferred, 1080p, 4k or WxH[@Hz]"));
        case -3: mp_raise_OSError(MP_EIO);
        case -4: mp_raise_OSError(MP_EPERM);
        default: mp_raise_OSError(MP_ENODEV);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(display_set_mode_obj, display_set_mode);

/* ── second screen (2026-12-18): the second HDMI output as an extended
 * display a script draws on.  kernel/screen2.rs; codes: -1 ENODEV, -2
 * ValueError, -3 EIO, -4 EPERM, -5 EBUSY-like "not extended" (ENXIO). */
extern int nexusai_scr2_info(unsigned int *out);
extern int nexusai_scr2_set_mode(unsigned int mode);
extern int nexusai_scr2_fill(int x, int y, int w, int h, unsigned int color);
extern int nexusai_scr2_blit(const unsigned char *ptr, unsigned int len,
                             unsigned int w, unsigned int h, unsigned int fmt,
                             int x, int y, unsigned int fit);
extern int nexusai_scr2_text(const unsigned char *ptr, unsigned int len,
                             int x, int y, unsigned int color,
                             unsigned int scale, int *end_x);
extern int nexusai_scr2_flip(void);

static void display_scr2_raise(int rc) {
    switch (rc) {
        case 0: return;
        case -2: mp_raise_ValueError(MP_ERROR_TEXT("bad argument, or picture data shorter than width*height"));
        case -3: mp_raise_OSError(MP_EIO);
        case -4: mp_raise_OSError(MP_EPERM);
        case -5: mp_raise_OSError(MP_ENXIO);
        default: mp_raise_OSError(MP_ENODEV);
    }
}

/* _display.screen2_info() -> (mode, width, height); mode 0 off, 1 mirror,
 * 2 extend.  OSError(ENODEV) without a second HDMI output. */
static mp_obj_t display_screen2_info(void) {
    unsigned int v[3] = {0, 0, 0};
    display_scr2_raise(nexusai_scr2_info(v));
    mp_obj_t items[3] = {
        mp_obj_new_int_from_uint(v[0]),
        mp_obj_new_int_from_uint(v[1]),
        mp_obj_new_int_from_uint(v[2]),
    };
    return mp_obj_new_tuple(3, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(display_screen2_info_obj, display_screen2_info);

/* _display.screen2_set_mode(mode) -> None */
static mp_obj_t display_screen2_set_mode(mp_obj_t mode_obj) {
    mp_int_t m = mp_obj_get_int(mode_obj);
    if (m < 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("bad mode"));
    }
    display_scr2_raise(nexusai_scr2_set_mode((unsigned int)m));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(display_screen2_set_mode_obj, display_screen2_set_mode);

/* _display.screen2_fill(x, y, w, h, color) -> None */
static mp_obj_t display_screen2_fill(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    display_scr2_raise(nexusai_scr2_fill(
        (int)mp_obj_get_int(args[0]), (int)mp_obj_get_int(args[1]),
        (int)mp_obj_get_int(args[2]), (int)mp_obj_get_int(args[3]),
        (unsigned int)mp_obj_get_int_truncated(args[4])));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(display_screen2_fill_obj, 5, 5, display_screen2_fill);

/* _display.screen2_blit(data, w, h, fmt, x, y, fit) -> None
 * fmt 0 RGB888, 1 BGR888, 2 XRGB8888, 3 grey8. */
static mp_obj_t display_screen2_blit(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    mp_buffer_info_t buf;
    mp_get_buffer_raise(args[0], &buf, MP_BUFFER_READ);
    mp_int_t w = mp_obj_get_int(args[1]);
    mp_int_t h = mp_obj_get_int(args[2]);
    mp_int_t fmt = mp_obj_get_int(args[3]);
    if (w <= 0 || h <= 0 || fmt < 0 || buf.len > 0xffffffffu) {
        mp_raise_ValueError(MP_ERROR_TEXT("bad picture size or format"));
    }
    display_scr2_raise(nexusai_scr2_blit(
        (const unsigned char *)buf.buf, (unsigned int)buf.len,
        (unsigned int)w, (unsigned int)h, (unsigned int)fmt,
        (int)mp_obj_get_int(args[4]), (int)mp_obj_get_int(args[5]),
        mp_obj_is_true(args[6]) ? 1u : 0u));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(display_screen2_blit_obj, 7, 7, display_screen2_blit);

/* _display.screen2_text(text, x, y, color, scale) -> x after the text */
static mp_obj_t display_screen2_text(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    size_t len = 0;
    const char *p = mp_obj_str_get_data(args[0], &len);
    mp_int_t scale = mp_obj_get_int(args[4]);
    int end_x = 0;
    display_scr2_raise(nexusai_scr2_text(
        (const unsigned char *)p, (unsigned int)len,
        (int)mp_obj_get_int(args[1]), (int)mp_obj_get_int(args[2]),
        (unsigned int)mp_obj_get_int_truncated(args[3]),
        scale < 1 ? 1u : (unsigned int)scale, &end_x));
    return mp_obj_new_int(end_x);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(display_screen2_text_obj, 5, 5, display_screen2_text);

/* _display.screen2_flip() -> None */
static mp_obj_t display_screen2_flip(void) {
    display_scr2_raise(nexusai_scr2_flip());
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(display_screen2_flip_obj, display_screen2_flip);

static const mp_rom_map_elem_t display_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__display)    },
    { MP_ROM_QSTR(MP_QSTR_info),     MP_ROM_PTR(&display_info_obj)     },
    { MP_ROM_QSTR(MP_QSTR_modes),    MP_ROM_PTR(&display_modes_obj)    },
    { MP_ROM_QSTR(MP_QSTR_policy),   MP_ROM_PTR(&display_policy_obj)   },
    { MP_ROM_QSTR(MP_QSTR_set_mode), MP_ROM_PTR(&display_set_mode_obj) },
    { MP_ROM_QSTR(MP_QSTR_screen2_info),     MP_ROM_PTR(&display_screen2_info_obj)     },
    { MP_ROM_QSTR(MP_QSTR_screen2_set_mode), MP_ROM_PTR(&display_screen2_set_mode_obj) },
    { MP_ROM_QSTR(MP_QSTR_screen2_fill),     MP_ROM_PTR(&display_screen2_fill_obj)     },
    { MP_ROM_QSTR(MP_QSTR_screen2_blit),     MP_ROM_PTR(&display_screen2_blit_obj)     },
    { MP_ROM_QSTR(MP_QSTR_screen2_text),     MP_ROM_PTR(&display_screen2_text_obj)     },
    { MP_ROM_QSTR(MP_QSTR_screen2_flip),     MP_ROM_PTR(&display_screen2_flip_obj)     },
};
MP_DEFINE_CONST_DICT(display_module_globals, display_module_globals_table);

const mp_obj_module_t mp_module_display = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&display_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__display, mp_module_display);

// ─────────────────────────────────────────────────────────────────────────────
// _img — image operations on packed frames (RGB888 / grey bytes), run as row
// bands on the kernel worker pool (src/kernel/img_ffi.rs, 2026-12-08).  Python
// on the device has no threads; one call here uses every core.  cv2.py wraps
// these.  Bad sizes raise ValueError, a missing camera OSError(ENODEV).
// ─────────────────────────────────────────────────────────────────────────────
extern int nexusai_img_convert(const unsigned char *src, unsigned int len, unsigned int code,
                               unsigned char *out, unsigned int out_len);
extern int nexusai_img_threshold(const unsigned char *src, unsigned int len, unsigned int thresh,
                                 unsigned int maxval, unsigned int kind, unsigned char *out);
extern int nexusai_img_absdiff(const unsigned char *a, const unsigned char *b, unsigned int len,
                               unsigned char *out);
extern int nexusai_img_crop(const unsigned char *src, unsigned int len, unsigned int w,
                            unsigned int h, unsigned int ch, unsigned int x, unsigned int y,
                            unsigned int cw, unsigned int chh, unsigned char *out);
extern int nexusai_img_resize(const unsigned char *src, unsigned int len, unsigned int w,
                              unsigned int h, unsigned int ch, unsigned int dw, unsigned int dh,
                              unsigned int bilinear, unsigned char *out);
extern int nexusai_img_blur(const unsigned char *src, unsigned int len, unsigned int w,
                            unsigned int h, unsigned int ch, unsigned int k, unsigned char *out);
extern int nexusai_img_hist(const unsigned char *src, unsigned int len, unsigned int ch,
                            unsigned int channel, unsigned int *out);
extern int nexusai_img_usb_resized(unsigned int k, unsigned int dw, unsigned int dh,
                                   unsigned char *out);

extern int nexusai_det_latest(unsigned long long *hdr, unsigned short *boxes);
extern int nexusai_det_status(unsigned long long *out);
extern int nexusai_seg_latest(unsigned long long *hdr, unsigned char *classes);
extern int nexusai_det_caption(unsigned long long *hdr, unsigned char *text);
extern int nexusai_det_on(const unsigned char *args, size_t len, unsigned char *msg, size_t cap);
extern int nexusai_det_off(void);

/* A frame dimension / count argument: 0..65535, else ValueError. */
static unsigned int img_dim(mp_obj_t o) {
    mp_int_t v = mp_obj_get_int(o);
    if (v < 0 || v > 65535) {
        mp_raise_ValueError(MP_ERROR_TEXT("image size out of range"));
    }
    return (unsigned int)v;
}

static mp_obj_t img_finish(vstr_t *vstr, int rc) {
    if (rc != 0) {
        vstr_clear(vstr);
        if (rc == -2) {
            mp_raise_type(&mp_type_MemoryError);
        }
        mp_raise_ValueError(MP_ERROR_TEXT("image size or arguments do not match the data"));
    }
    return mp_obj_new_bytes_from_vstr(vstr);
}

/* _img.convert(src, code) → bytes; code 0 swap R/B, 1 RGB→grey, 2 BGR→grey, 3 grey→RGB */
static mp_obj_t img_convert(mp_obj_t src_obj, mp_obj_t code_obj) {
    mp_buffer_info_t b;
    mp_get_buffer_raise(src_obj, &b, MP_BUFFER_READ);
    mp_int_t code = mp_obj_get_int(code_obj);
    size_t out_len = code == 0 ? b.len : (code == 3 ? b.len * 3 : b.len / 3);
    if (code < 0 || code > 3 || b.len == 0 || b.len > 0x7fffffffu / 3) {
        mp_raise_ValueError(MP_ERROR_TEXT("image size or arguments do not match the data"));
    }
    vstr_t vstr;
    vstr_init_len(&vstr, out_len);
    return img_finish(&vstr, nexusai_img_convert(b.buf, (unsigned int)b.len, (unsigned int)code,
                                                 (unsigned char *)vstr.buf, (unsigned int)out_len));
}
MP_DEFINE_CONST_FUN_OBJ_2(img_convert_obj, img_convert);

/* _img.threshold(src, thresh, maxval, kind) → bytes */
static mp_obj_t img_threshold(size_t n, const mp_obj_t *a) {
    (void)n;
    mp_buffer_info_t b;
    mp_get_buffer_raise(a[0], &b, MP_BUFFER_READ);
    mp_int_t t = mp_obj_get_int(a[1]), m = mp_obj_get_int(a[2]), kind = mp_obj_get_int(a[3]);
    if (t < 0) { t = 0; }
    if (m < 0) { m = 0; }
    if (kind < 0 || b.len == 0 || b.len > 0x7fffffffu) {
        mp_raise_ValueError(MP_ERROR_TEXT("image size or arguments do not match the data"));
    }
    vstr_t vstr;
    vstr_init_len(&vstr, b.len);
    return img_finish(&vstr, nexusai_img_threshold(b.buf, (unsigned int)b.len, (unsigned int)t,
                                                   (unsigned int)m, (unsigned int)kind,
                                                   (unsigned char *)vstr.buf));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(img_threshold_obj, 4, 4, img_threshold);

/* _img.absdiff(a, b) → bytes */
static mp_obj_t img_absdiff(mp_obj_t a_obj, mp_obj_t b_obj) {
    mp_buffer_info_t a, b;
    mp_get_buffer_raise(a_obj, &a, MP_BUFFER_READ);
    mp_get_buffer_raise(b_obj, &b, MP_BUFFER_READ);
    if (a.len != b.len || a.len == 0 || a.len > 0x7fffffffu) {
        mp_raise_ValueError(MP_ERROR_TEXT("image size or arguments do not match the data"));
    }
    vstr_t vstr;
    vstr_init_len(&vstr, a.len);
    return img_finish(&vstr, nexusai_img_absdiff(a.buf, b.buf, (unsigned int)a.len,
                                                 (unsigned char *)vstr.buf));
}
MP_DEFINE_CONST_FUN_OBJ_2(img_absdiff_obj, img_absdiff);

/* _img.crop(src, w, h, ch, x, y, cw, chh) → bytes */
static mp_obj_t img_crop(size_t n, const mp_obj_t *a) {
    (void)n;
    mp_buffer_info_t b;
    mp_get_buffer_raise(a[0], &b, MP_BUFFER_READ);
    unsigned int w = img_dim(a[1]), h = img_dim(a[2]), ch = img_dim(a[3]);
    unsigned int x = img_dim(a[4]), y = img_dim(a[5]), cw = img_dim(a[6]), chh = img_dim(a[7]);
    if (ch > 3 || b.len > 0x7fffffffu) {
        mp_raise_ValueError(MP_ERROR_TEXT("image size or arguments do not match the data"));
    }
    vstr_t vstr;
    vstr_init_len(&vstr, (size_t)cw * chh * ch);
    return img_finish(&vstr, nexusai_img_crop(b.buf, (unsigned int)b.len, w, h, ch, x, y, cw, chh,
                                              (unsigned char *)vstr.buf));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(img_crop_obj, 8, 8, img_crop);

/* _img.resize(src, w, h, ch, dw, dh, bilinear) → bytes */
static mp_obj_t img_resize(size_t n, const mp_obj_t *a) {
    (void)n;
    mp_buffer_info_t b;
    mp_get_buffer_raise(a[0], &b, MP_BUFFER_READ);
    unsigned int w = img_dim(a[1]), h = img_dim(a[2]), ch = img_dim(a[3]);
    unsigned int dw = img_dim(a[4]), dh = img_dim(a[5]);
    /* 8192 x 8192 x 3 output cap: a typo must not ask the GC for gigabytes. */
    if (ch > 3 || dw > 8192 || dh > 8192 || b.len > 0x7fffffffu) {
        mp_raise_ValueError(MP_ERROR_TEXT("image size or arguments do not match the data"));
    }
    vstr_t vstr;
    vstr_init_len(&vstr, (size_t)dw * dh * ch);
    return img_finish(&vstr, nexusai_img_resize(b.buf, (unsigned int)b.len, w, h, ch, dw, dh,
                                                mp_obj_is_true(a[6]) ? 1u : 0u,
                                                (unsigned char *)vstr.buf));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(img_resize_obj, 7, 7, img_resize);

/* _img.blur(src, w, h, ch, k) → bytes */
static mp_obj_t img_blur(size_t n, const mp_obj_t *a) {
    (void)n;
    mp_buffer_info_t b;
    mp_get_buffer_raise(a[0], &b, MP_BUFFER_READ);
    unsigned int w = img_dim(a[1]), h = img_dim(a[2]), ch = img_dim(a[3]), k = img_dim(a[4]);
    if (b.len == 0 || b.len > 0x7fffffffu) {
        mp_raise_ValueError(MP_ERROR_TEXT("image size or arguments do not match the data"));
    }
    vstr_t vstr;
    vstr_init_len(&vstr, b.len);
    return img_finish(&vstr, nexusai_img_blur(b.buf, (unsigned int)b.len, w, h, ch, k,
                                              (unsigned char *)vstr.buf));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(img_blur_obj, 5, 5, img_blur);

/* _img.hist(src, ch, channel) → list of 256 ints */
static mp_obj_t img_hist(mp_obj_t src_obj, mp_obj_t ch_obj, mp_obj_t channel_obj) {
    mp_buffer_info_t b;
    mp_get_buffer_raise(src_obj, &b, MP_BUFFER_READ);
    unsigned int bins[256];
    if (b.len > 0x7fffffffu
        || nexusai_img_hist(b.buf, (unsigned int)b.len, img_dim(ch_obj), img_dim(channel_obj), bins) != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("image size or arguments do not match the data"));
    }
    mp_obj_t list = mp_obj_new_list(256, NULL);
    mp_obj_list_t *l = MP_OBJ_TO_PTR(list);
    for (int i = 0; i < 256; i++) {
        l->items[i] = mp_obj_new_int_from_uint(bins[i]);
    }
    return list;
}
MP_DEFINE_CONST_FUN_OBJ_3(img_hist_obj, img_hist);

/* _img.usb_pair(dw, dh) → (frame0, frame1): each a dw x dh RGB888 bytes of
 * that USB camera's NEW frame, or None (no new frame yet / camera absent).
 * Raises OSError(ENODEV) when neither camera is connected. */
static mp_obj_t img_usb_pair(mp_obj_t dw_obj, mp_obj_t dh_obj) {
    unsigned int dw = img_dim(dw_obj), dh = img_dim(dh_obj);
    if (dw == 0 || dh == 0 || dw > 8192 || dh > 8192) {
        mp_raise_ValueError(MP_ERROR_TEXT("image size out of range"));
    }
    if (!nexusai_cam_usb_present(0) && !nexusai_cam_usb_present(1)) {
        mp_raise_OSError(MP_ENODEV);
    }
    mp_obj_t items[2] = { mp_const_none, mp_const_none };
    for (unsigned int k = 0; k < 2; k++) {
        if (!nexusai_cam_usb_present(k)) {
            continue;
        }
        vstr_t vstr;
        vstr_init_len(&vstr, (size_t)dw * dh * 3);
        if (nexusai_img_usb_resized(k, dw, dh, (unsigned char *)vstr.buf) == 1) {
            items[k] = mp_obj_new_bytes_from_vstr(&vstr);
        } else {
            vstr_clear(&vstr);
        }
    }
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_2(img_usb_pair_obj, img_usb_pair);

/* _img.detections() -> None, or (seq, age_ms, [(x, y, w, h, cls, score_x1000), ...]).
 * READ ONLY view of the kernel's real-time detection result (detection aid). */
static mp_obj_t img_detections(void) {
    unsigned long long hdr[3];
    unsigned short bx[600];
    int n = nexusai_det_latest(hdr, bx);
    if (n < 0) {
        return mp_const_none;
    }
    mp_obj_t list = mp_obj_new_list(n, NULL);
    mp_obj_list_t *l = MP_OBJ_TO_PTR(list);
    for (int i = 0; i < n; i++) {
        mp_obj_t t[6];
        for (int j = 0; j < 6; j++) {
            t[j] = MP_OBJ_NEW_SMALL_INT(bx[i * 6 + j]);
        }
        l->items[i] = mp_obj_new_tuple(6, t);
    }
    mp_obj_t r[3] = { mp_obj_new_int_from_uint((mp_uint_t)hdr[0]), mp_obj_new_int_from_uint((mp_uint_t)hdr[1]), list };
    return mp_obj_new_tuple(3, r);
}
MP_DEFINE_CONST_FUN_OBJ_0(img_detections_obj, img_detections);

/* _img.segmentation() -> None, or (seq, age_ms, w, h, classes bytes w*h).
 * READ ONLY view of the kernel's coarse segmentation class map. */
static mp_obj_t img_segmentation(void) {
    unsigned long long hdr[4];
    vstr_t vstr;
    vstr_init_len(&vstr, 160 * 90);
    if (nexusai_seg_latest(hdr, (unsigned char *)vstr.buf) != 0) {
        vstr_clear(&vstr);
        return mp_const_none;
    }
    mp_obj_t r[5] = {
        mp_obj_new_int_from_uint((mp_uint_t)hdr[0]),
        mp_obj_new_int_from_uint((mp_uint_t)hdr[1]),
        MP_OBJ_NEW_SMALL_INT((mp_int_t)hdr[2]),
        MP_OBJ_NEW_SMALL_INT((mp_int_t)hdr[3]),
        mp_obj_new_bytes_from_vstr(&vstr),
    };
    return mp_obj_new_tuple(5, r);
}
MP_DEFINE_CONST_FUN_OBJ_0(img_segmentation_obj, img_segmentation);

/* _img.caption() -> None, or (seq, age_ms, text str).  READ ONLY view of the
 * kernel's generated text (txt layer); printable ASCII, at most 240 bytes. */
static mp_obj_t img_caption(void) {
    unsigned long long hdr[3];
    unsigned char buf[240];
    int n = nexusai_det_caption(hdr, buf);
    if (n <= 0) {
        return mp_const_none;
    }
    mp_obj_t r[3] = {
        mp_obj_new_int_from_uint((mp_uint_t)hdr[0]),
        mp_obj_new_int_from_uint((mp_uint_t)hdr[1]),
        mp_obj_new_str((const char *)buf, (size_t)n),
    };
    return mp_obj_new_tuple(3, r);
}
MP_DEFINE_CONST_FUN_OBJ_0(img_caption_obj, img_caption);

/* _img.detect_status() -> (state, reason, captured, detected, dropped, failed) */
static mp_obj_t img_detect_status(void) {
    unsigned long long o[6];
    if (nexusai_det_status(o) != 0) {
        return mp_const_none;
    }
    mp_obj_t t[6];
    for (int i = 0; i < 6; i++) {
        t[i] = mp_obj_new_int_from_uint((mp_uint_t)o[i]);
    }
    return mp_obj_new_tuple(6, t);
}
MP_DEFINE_CONST_FUN_OBJ_0(img_detect_status_obj, img_detect_status);

/* _img.detect_on(args) -> None when the detector runs, else the reason (str).
 * `args` = what would follow `detect on` at the console.  Start of the
 * real-time detector by an app (2027-01-01, owner decision): the right
 * `detect`, never an agent's script, models under /sandbox or /opt/nxmodels.
 * Loads models and may open a camera: refused inside a voice / model tick. */
static mp_obj_t img_detect_on(mp_obj_t args_obj) {
    audio_tick_refuse();
    size_t len;
    const char *args = mp_obj_str_get_data(args_obj, &len);
    unsigned char msg[320];
    int n = nexusai_det_on((const unsigned char *)args, len, msg, sizeof(msg));
    if (n == 0) {
        return mp_const_none;
    }
    if (n < 0) {
        return mp_obj_new_str("detect on: refused", 18);
    }
    return mp_obj_new_str((const char *)msg, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_1(img_detect_on_obj, img_detect_on);

/* _img.detect_off() -> 1 stopped, 0 nothing this script started runs,
 * -1 busy.  Never stops a session a person started at the console. */
static mp_obj_t img_detect_off(void) {
    audio_tick_refuse();
    return MP_OBJ_NEW_SMALL_INT(nexusai_det_off());
}
MP_DEFINE_CONST_FUN_OBJ_0(img_detect_off_obj, img_detect_off);

static const mp_rom_map_elem_t img_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR_detect_on),     MP_ROM_PTR(&img_detect_on_obj)     },
    { MP_ROM_QSTR(MP_QSTR_detect_off),    MP_ROM_PTR(&img_detect_off_obj)    },
    { MP_ROM_QSTR(MP_QSTR_detections),    MP_ROM_PTR(&img_detections_obj)    },
    { MP_ROM_QSTR(MP_QSTR_detect_status), MP_ROM_PTR(&img_detect_status_obj) },
    { MP_ROM_QSTR(MP_QSTR_segmentation),  MP_ROM_PTR(&img_segmentation_obj)  },
    { MP_ROM_QSTR(MP_QSTR_caption),       MP_ROM_PTR(&img_caption_obj)       },
    { MP_ROM_QSTR(MP_QSTR___name__),  MP_ROM_QSTR(MP_QSTR__img)        },
    { MP_ROM_QSTR(MP_QSTR_convert),   MP_ROM_PTR(&img_convert_obj)     },
    { MP_ROM_QSTR(MP_QSTR_threshold), MP_ROM_PTR(&img_threshold_obj)   },
    { MP_ROM_QSTR(MP_QSTR_absdiff),   MP_ROM_PTR(&img_absdiff_obj)     },
    { MP_ROM_QSTR(MP_QSTR_crop),      MP_ROM_PTR(&img_crop_obj)        },
    { MP_ROM_QSTR(MP_QSTR_resize),    MP_ROM_PTR(&img_resize_obj)      },
    { MP_ROM_QSTR(MP_QSTR_blur),      MP_ROM_PTR(&img_blur_obj)        },
    { MP_ROM_QSTR(MP_QSTR_hist),      MP_ROM_PTR(&img_hist_obj)        },
    { MP_ROM_QSTR(MP_QSTR_usb_pair),  MP_ROM_PTR(&img_usb_pair_obj)    },
};
MP_DEFINE_CONST_DICT(img_module_globals, img_module_globals_table);

const mp_obj_module_t mp_module_img = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&img_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__img, mp_module_img);

// ─────────────────────────────────────────────────────────────────────────────
// _pdf — text, tables, figures of a PDF file (src/kernel/pdf_ffi.rs, 2026-12-28); pdf.py wraps
// it.  Takes the bytes of the file, never a path.  The kernel keeps the result
// until it is copied here; `nexusai_pdf_drop` overwrites it.
// ─────────────────────────────────────────────────────────────────────────────
extern int nexusai_pdf_info(const unsigned char *data, size_t len, size_t stack_used);
extern int nexusai_pdf_read(const unsigned char *data, size_t len, unsigned int first,
                            unsigned int count, bool layout, size_t stack_used);
extern const unsigned char *nexusai_pdf_note(size_t *len);
extern int nexusai_pdf_page(unsigned int i, const unsigned char **text, size_t *len,
                            unsigned int *counts);
extern int nexusai_pdf_parts(const unsigned char *data, size_t len, unsigned int index,
                             size_t stack_used);
extern int nexusai_pdf_picture(const unsigned char *data, size_t len, unsigned int index,
                               int figure, unsigned int *counts, size_t stack_used);
extern int nexusai_pdf_fetch(const unsigned char *url, size_t len, bool doc, size_t stack_used);
extern const unsigned char *nexusai_pdf_data(size_t *len);
extern void nexusai_pdf_drop(void);
static void nexusai_vm_action(int action);

/* Raise what a negative result stands for; every Rust frame has returned. */
static void pdf_check(int rc) {
    if (rc >= 0) {
        return;
    }
    if (rc == -3 || rc == -4) {
        nexusai_vm_action(rc == -3 ? 1 : 2);
        mp_handle_pending(true);
    }
    if (rc == -2) {
        nexusai_pdf_drop();
        mp_raise_type(&mp_type_MemoryError);
    }
    size_t n;
    const unsigned char *why = nexusai_pdf_note(&n);
    mp_obj_t text = mp_obj_new_str((const char *)why, n);
    nexusai_pdf_drop();
    nlr_raise(mp_obj_new_exception_arg1(rc == -5 ? &mp_type_OSError : &mp_type_ValueError, text));
}

/* _pdf.info(data) -> (pages, title or None) */
static mp_obj_t pdf_info(mp_obj_t data_obj) {
    mp_buffer_info_t b;
    mp_get_buffer_raise(data_obj, &b, MP_BUFFER_READ);
    int rc = nexusai_pdf_info(b.buf, b.len, (size_t)mp_stack_usage());
    pdf_check(rc);
    size_t n;
    const unsigned char *title = nexusai_pdf_note(&n);
    mp_obj_t t[2] = {
        mp_obj_new_int(rc),
        n ? mp_obj_new_str((const char *)title, n) : mp_const_none,
    };
    nexusai_pdf_drop();
    return mp_obj_new_tuple(2, t);
}
MP_DEFINE_CONST_FUN_OBJ_1(pdf_info_obj, pdf_info);

/* _pdf.read(data, first, count, layout) -> [(text, images, unmapped, cut, error), ...];
 * may hold fewer pages than asked for (about 1 MiB of text per call). */
static mp_obj_t pdf_read(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    mp_buffer_info_t b;
    mp_get_buffer_raise(args[0], &b, MP_BUFFER_READ);
    mp_int_t first = mp_obj_get_int(args[1]);
    mp_int_t count = mp_obj_get_int(args[2]);
    if (first < 0 || first > 0xffff || count < 1 || count > 0xffff) {
        mp_raise_ValueError(MP_ERROR_TEXT("page number out of range"));
    }
    int rc = nexusai_pdf_read(b.buf, b.len, (unsigned int)first, (unsigned int)count,
                              mp_obj_is_true(args[3]), (size_t)mp_stack_usage());
    pdf_check(rc);
    mp_obj_t list = mp_obj_new_list(0, NULL);
    for (int i = 0; i < rc; i++) {
        const unsigned char *text;
        size_t n;
        unsigned int counts[3];
        int bad = nexusai_pdf_page((unsigned int)i, &text, &n, counts);
        if (bad < 0) {
            break;
        }
        mp_obj_t words = mp_obj_new_str((const char *)text, n);
        mp_obj_t row[5] = {
            bad ? MP_OBJ_NEW_QSTR(MP_QSTR_) : words,
            mp_obj_new_int_from_uint(counts[0]),
            mp_obj_new_int_from_uint(counts[1]),
            mp_obj_new_bool(counts[2]),
            bad ? words : mp_const_none,
        };
        mp_obj_list_append(list, mp_obj_new_tuple(5, row));
    }
    nexusai_pdf_drop();
    return list;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(pdf_read_obj, 4, 4, pdf_read);

static unsigned int pdf_page_number(mp_obj_t o) {
    mp_int_t i = mp_obj_get_int(o);
    if (i < 0 || i > 0xffff) {
        mp_raise_ValueError(MP_ERROR_TEXT("page number out of range"));
    }
    return (unsigned int)i;
}

/* _pdf.parts(data, page) -> str, the records of nexusai_pdf_parts */
static mp_obj_t pdf_parts(mp_obj_t data_obj, mp_obj_t page_obj) {
    mp_buffer_info_t b;
    mp_get_buffer_raise(data_obj, &b, MP_BUFFER_READ);
    pdf_check(nexusai_pdf_parts(b.buf, b.len, pdf_page_number(page_obj),
                                (size_t)mp_stack_usage()));
    size_t n;
    const unsigned char *s = nexusai_pdf_note(&n);
    mp_obj_t out = mp_obj_new_str((const char *)s, n);
    nexusai_pdf_drop();
    return out;
}
MP_DEFINE_CONST_FUN_OBJ_2(pdf_parts_obj, pdf_parts);

/* _pdf.picture(data, page, figure or -1) -> (kind, width, height, missing, bytes) */
static mp_obj_t pdf_picture(mp_obj_t data_obj, mp_obj_t page_obj, mp_obj_t figure_obj) {
    mp_buffer_info_t b;
    mp_get_buffer_raise(data_obj, &b, MP_BUFFER_READ);
    mp_int_t figure = mp_obj_get_int(figure_obj);
    if (figure < -1 || figure > 0xffff) {
        mp_raise_ValueError(MP_ERROR_TEXT("no such figure"));
    }
    unsigned int counts[3];
    pdf_check(nexusai_pdf_picture(b.buf, b.len, pdf_page_number(page_obj), (int)figure, counts,
                                  (size_t)mp_stack_usage()));
    size_t n;
    const unsigned char *s = nexusai_pdf_note(&n);
    mp_obj_t t[5];
    t[0] = mp_obj_new_str((const char *)s, n);
    for (int i = 0; i < 3; i++) {
        t[i + 1] = mp_obj_new_int_from_uint(counts[i]);
    }
    s = nexusai_pdf_data(&n);
    t[4] = mp_obj_new_bytes(s, n);
    nexusai_pdf_drop();
    return mp_obj_new_tuple(5, t);
}
MP_DEFINE_CONST_FUN_OBJ_3(pdf_picture_obj, pdf_picture);

static mp_obj_t pdf_fetch_as(mp_obj_t url_obj, bool doc) {
    audio_tick_refuse();
    size_t n;
    const char *url = mp_obj_str_get_data(url_obj, &n);
    pdf_check(nexusai_pdf_fetch((const unsigned char *)url, n, doc, (size_t)mp_stack_usage()));
    const unsigned char *s = nexusai_pdf_data(&n);
    mp_obj_t out = mp_obj_new_bytes(s, n);
    nexusai_pdf_drop();
    return out;
}
/* _pdf.fetch(url) -> bytes; OSError when it cannot be had */
static mp_obj_t pdf_fetch(mp_obj_t url_obj) {
    return pdf_fetch_as(url_obj, false);
}
MP_DEFINE_CONST_FUN_OBJ_1(pdf_fetch_obj, pdf_fetch);

static const mp_rom_map_elem_t pdf_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__pdf)     },
    { MP_ROM_QSTR(MP_QSTR_info),     MP_ROM_PTR(&pdf_info_obj)     },
    { MP_ROM_QSTR(MP_QSTR_read),     MP_ROM_PTR(&pdf_read_obj)     },
    { MP_ROM_QSTR(MP_QSTR_parts),    MP_ROM_PTR(&pdf_parts_obj)    },
    { MP_ROM_QSTR(MP_QSTR_picture),  MP_ROM_PTR(&pdf_picture_obj)  },
    { MP_ROM_QSTR(MP_QSTR_fetch),    MP_ROM_PTR(&pdf_fetch_obj)    },
};
MP_DEFINE_CONST_DICT(pdf_module_globals, pdf_module_globals_table);

const mp_obj_module_t mp_module_pdf = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&pdf_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__pdf, mp_module_pdf);

// _sso — one request to a sign-in server (src/kernel/sso_ffi.rs, 2026-12-29);
// sso.py wraps it.  The answer comes and goes like that of _pdf.
extern int nexusai_sso_ask(const unsigned char *url, size_t url_len, const unsigned char *form,
                           size_t form_len, size_t stack_used);

/* _sso.ask(url, form) -> (status, bytes); GET when form is empty, else POST */
static mp_obj_t sso_ask(mp_obj_t url_obj, mp_obj_t form_obj) {
    audio_tick_refuse();
    size_t n, m;
    const char *url = mp_obj_str_get_data(url_obj, &n);
    const char *form = mp_obj_str_get_data(form_obj, &m);
    int rc = nexusai_sso_ask((const unsigned char *)url, n, (const unsigned char *)form, m,
                             (size_t)mp_stack_usage());
    pdf_check(rc);
    const unsigned char *s = nexusai_pdf_data(&n);
    mp_obj_t t[2] = { MP_OBJ_NEW_SMALL_INT(rc), mp_obj_new_bytes(s, n) };
    nexusai_pdf_drop();
    return mp_obj_new_tuple(2, t);
}
MP_DEFINE_CONST_FUN_OBJ_2(sso_ask_obj, sso_ask);

static const mp_rom_map_elem_t sso_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__sso)  },
    { MP_ROM_QSTR(MP_QSTR_ask),      MP_ROM_PTR(&sso_ask_obj)   },
};
MP_DEFINE_CONST_DICT(sso_module_globals, sso_module_globals_table);

const mp_obj_module_t mp_module_sso = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&sso_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__sso, mp_module_sso);

// _html — pages of gui.Browser (src/kernel/html_ffi.rs, 2026-12-29); gui.py
// wraps it.  Results come and go like those of _pdf.
extern int nexusai_html_call(unsigned int op, unsigned int id, const unsigned char *data,
                             size_t data_len, const unsigned char *text, size_t text_len,
                             const int *n, size_t stack_used);
extern int nexusai_html_fetch(const unsigned char *url, size_t len, unsigned int kind,
                              size_t stack_used);

/* _html.call(op, id, data, text, *numbers) -> (int, str) */
static mp_obj_t html_call(size_t n_args, const mp_obj_t *args) {
    mp_buffer_info_t b;
    mp_get_buffer_raise(args[2], &b, MP_BUFFER_READ);
    size_t len;
    const char *text = mp_obj_str_get_data(args[3], &len);
    int n[6] = {0};
    for (size_t i = 4; i < n_args; i++) {
        n[i - 4] = (int)mp_obj_get_int(args[i]);
    }
    int rc = nexusai_html_call((unsigned int)mp_obj_get_int(args[0]),
                               (unsigned int)mp_obj_get_int(args[1]), b.buf, b.len,
                               (const unsigned char *)text, len, n, (size_t)mp_stack_usage());
    pdf_check(rc);
    const unsigned char *s = nexusai_pdf_note(&len);
    mp_obj_t t[2] = { mp_obj_new_int(rc), mp_obj_new_str((const char *)s, len) };
    nexusai_pdf_drop();
    return mp_obj_new_tuple(2, t);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(html_call_obj, 4, 10, html_call);

/* _html.fetch(url, kind) -> bytes */
static mp_obj_t html_fetch(mp_obj_t url_obj, mp_obj_t kind_obj) {
    audio_tick_refuse();
    size_t n;
    const char *url = mp_obj_str_get_data(url_obj, &n);
    pdf_check(nexusai_html_fetch((const unsigned char *)url, n,
                                 (unsigned int)mp_obj_get_int(kind_obj),
                                 (size_t)mp_stack_usage()));
    const unsigned char *s = nexusai_pdf_data(&n);
    mp_obj_t data = mp_obj_new_bytes(s, n);
    nexusai_pdf_drop();
    return data;
}
MP_DEFINE_CONST_FUN_OBJ_2(html_fetch_obj, html_fetch);

static const mp_rom_map_elem_t html_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__html)     },
    { MP_ROM_QSTR(MP_QSTR_call),     MP_ROM_PTR(&html_call_obj)     },
    { MP_ROM_QSTR(MP_QSTR_fetch),    MP_ROM_PTR(&html_fetch_obj)    },
};
MP_DEFINE_CONST_DICT(html_module_globals, html_module_globals_table);

const mp_obj_module_t mp_module_html = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&html_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__html, mp_module_html);

// _doc — HTML, Word and PowerPoint files (src/kernel/doc_ffi.rs, 2026-12-29);
// doc.py wraps it.  Results come and go like those of _pdf.
extern int nexusai_doc_info(const unsigned char *data, size_t len, size_t stack_used);
extern int nexusai_doc_part(const unsigned char *data, size_t len, unsigned int index,
                            size_t stack_used);
extern int nexusai_doc_picture(const unsigned char *data, size_t len, unsigned int index,
                               size_t stack_used);

static mp_obj_t doc_note(void) {
    size_t n;
    const unsigned char *s = nexusai_pdf_note(&n);
    mp_obj_t text = mp_obj_new_str((const char *)s, n);
    nexusai_pdf_drop();
    return text;
}

/* _doc.info(data) -> str, the records of nexusai_doc_info */
static mp_obj_t doc_info(mp_obj_t data_obj) {
    mp_buffer_info_t b;
    mp_get_buffer_raise(data_obj, &b, MP_BUFFER_READ);
    pdf_check(nexusai_doc_info(b.buf, b.len, (size_t)mp_stack_usage()));
    return doc_note();
}
MP_DEFINE_CONST_FUN_OBJ_1(doc_info_obj, doc_info);

/* _doc.part(data, i) -> str, the records of nexusai_doc_part */
static mp_obj_t doc_part(mp_obj_t data_obj, mp_obj_t i_obj) {
    mp_buffer_info_t b;
    mp_get_buffer_raise(data_obj, &b, MP_BUFFER_READ);
    pdf_check(nexusai_doc_part(b.buf, b.len, pdf_page_number(i_obj), (size_t)mp_stack_usage()));
    return doc_note();
}
MP_DEFINE_CONST_FUN_OBJ_2(doc_part_obj, doc_part);

/* _doc.picture(data, i) -> bytes */
static mp_obj_t doc_picture(mp_obj_t data_obj, mp_obj_t i_obj) {
    mp_buffer_info_t b;
    mp_get_buffer_raise(data_obj, &b, MP_BUFFER_READ);
    pdf_check(nexusai_doc_picture(b.buf, b.len, pdf_page_number(i_obj), (size_t)mp_stack_usage()));
    size_t n;
    const unsigned char *s = nexusai_pdf_data(&n);
    mp_obj_t data = mp_obj_new_bytes(s, n);
    nexusai_pdf_drop();
    return data;
}
MP_DEFINE_CONST_FUN_OBJ_2(doc_picture_obj, doc_picture);

/* _doc.fetch(url) -> bytes */
static mp_obj_t doc_fetch(mp_obj_t url_obj) {
    return pdf_fetch_as(url_obj, true);
}
MP_DEFINE_CONST_FUN_OBJ_1(doc_fetch_obj, doc_fetch);

static const mp_rom_map_elem_t doc_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__doc)     },
    { MP_ROM_QSTR(MP_QSTR_info),     MP_ROM_PTR(&doc_info_obj)     },
    { MP_ROM_QSTR(MP_QSTR_part),     MP_ROM_PTR(&doc_part_obj)     },
    { MP_ROM_QSTR(MP_QSTR_picture),  MP_ROM_PTR(&doc_picture_obj)  },
    { MP_ROM_QSTR(MP_QSTR_fetch),    MP_ROM_PTR(&doc_fetch_obj)    },
};
MP_DEFINE_CONST_DICT(doc_module_globals, doc_module_globals_table);

const mp_obj_module_t mp_module_doc = {
    .base = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&doc_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__doc, mp_module_doc);

// ─────────────────────────────────────────────────────────────────────────────
// _audio — board codec (ES8316 / 5B ES8388) playback, ES8316 capture, say/listen
// ─────────────────────────────────────────────────────────────────────────────

extern int          nexusai_audio_probe(void);
extern int          nexusai_audio_init(unsigned int sample_rate,
                                       unsigned int channels,
                                       unsigned int bits);
extern unsigned int nexusai_audio_state(void);
extern int          nexusai_audio_play_start(void);
extern int          nexusai_audio_play_stop(void);
extern int          nexusai_audio_write_samples(const unsigned char *buf, unsigned int len);
extern int          nexusai_audio_record_start(void);
extern int          nexusai_audio_record_stop(void);
extern int          nexusai_audio_read_samples(unsigned char *buf, unsigned int max_bytes);
extern int          nexusai_audio_set_volume(unsigned int level);
extern int          nexusai_audio_headphone_detected(void);
extern int          nexusai_audio_say(const unsigned char *text, unsigned int len);
extern int          nexusai_audio_say_live(const unsigned char *text, unsigned int len);
extern void         nexusai_audio_live_finish(void);
extern int          nexusai_audio_answer(const unsigned char *sys, unsigned int sys_len,
                                         const unsigned char *user, unsigned int user_len,
                                         unsigned int max_tokens, int speak,
                                         unsigned char *out, unsigned int out_cap);
extern int          nexusai_audio_listen(const unsigned char *path, unsigned int path_len,
                                         unsigned char *out, unsigned int out_cap);
extern int          nexusai_audio_listen_pcm(const unsigned char *buf, unsigned int len,
                                             unsigned int rate, unsigned int channels,
                                             unsigned char *out, unsigned int out_cap);
extern int          nexusai_audio_live_speaking(void);

/* Tick of a long voice call (2026-12-14, asyncio): `_audio.answer` and
 * `_audio.listen` take an optional Python callable that the kernel calls
 * between two tokens / recogniser steps, so other asyncio tasks run while
 * the model works (`asyncio._pump`).
 *
 * The callable runs INSIDE the kernel call, so:
 *  - it is a protected call: an exception (a task's bug, Ctrl-C from the VM
 *    hook, a stack-depth RuntimeError) must never unwind through the Rust
 *    frames of a running inference.  It is kept, the kernel is told to stop
 *    (non-zero), and the native re-raises it after the kernel returned;
 *  - no second long voice call may start from inside it (audio_tick_depth):
 *    the engine is mid-answer.  Python serialises with a lock, this is the
 *    backstop;
 *  - the callable and the kept exception are reachable from the native's
 *    own C frame / are used before any further Python allocation. */
static mp_obj_t audio_tick_cb = MP_OBJ_NULL;
static mp_obj_t audio_tick_exc = MP_OBJ_NULL;
/* audio_tick_depth is defined above audio_tick_refuse(). */
static int audio_call_active = 0;

int nexusai_audio_tick_c(void) {
    if (audio_tick_exc != MP_OBJ_NULL) {
        return 1;
    }
    if (audio_tick_cb == MP_OBJ_NULL) {
        return 0;
    }
    nlr_buf_t nlr;
    audio_tick_depth++;
    if (nlr_push(&nlr) == 0) {
        mp_call_function_0(audio_tick_cb);
        nlr_pop();
        audio_tick_depth--;
        return 0;
    }
    audio_tick_depth--;
    audio_tick_exc = MP_OBJ_FROM_PTR(nlr.ret_val);
    return 1;
}

/* Enter a long voice call.  Refused from inside a tick and while another
 * such call is on the stack. */
static void audio_call_begin(mp_obj_t tick) {
    if (audio_tick_depth > 0 || audio_call_active) {
        mp_raise_msg(&mp_type_RuntimeError,
                     MP_ERROR_TEXT("busy - another model or voice call is running"));
    }
    if (tick != mp_const_none && !mp_obj_is_callable(tick)) {
        mp_raise_TypeError(MP_ERROR_TEXT("_audio: tick must be callable"));
    }
    audio_call_active = 1;
    audio_tick_exc = MP_OBJ_NULL;
    audio_tick_cb = tick == mp_const_none ? MP_OBJ_NULL : tick;
}

/* Leave it; re-raise what the tick raised, if anything. */
static void audio_call_end(vstr_t *vstr) {
    mp_obj_t exc = audio_tick_exc;
    audio_call_active = 0;
    audio_tick_cb = MP_OBJ_NULL;
    audio_tick_exc = MP_OBJ_NULL;
    if (exc != MP_OBJ_NULL) {
        if (vstr != NULL) {
            vstr_clear(vstr);
        }
        nlr_raise(exc);
    }
}

/* _audio.probe() -> bool */
static mp_obj_t audio_probe_fn(void) {
    return mp_obj_new_bool(nexusai_audio_probe() != 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(audio_probe_obj, audio_probe_fn);

/* _audio.init(sample_rate, channels, bits) -> True or raise OSError */
static mp_obj_t audio_init_fn(mp_obj_t sr_obj, mp_obj_t ch_obj, mp_obj_t bits_obj) {
    int rc = nexusai_audio_init(
        (unsigned int)mp_obj_get_int(sr_obj),
        (unsigned int)mp_obj_get_int(ch_obj),
        (unsigned int)mp_obj_get_int(bits_obj)
    );
    if (rc != 0) {
        mp_raise_OSError(MP_EINVAL);
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_3(audio_init_obj, audio_init_fn);

/* _audio.state() -> int (0=uninit, 1=ready, 2=playing, 3=recording, 4=error) */
static mp_obj_t audio_state_fn(void) {
    return mp_obj_new_int_from_uint(nexusai_audio_state());
}
MP_DEFINE_CONST_FUN_OBJ_0(audio_state_obj, audio_state_fn);

/* _audio.play_start() / _audio.play_stop() -> True or raise OSError */
static mp_obj_t audio_play_start_fn(void) {
    if (nexusai_audio_play_start() != 0) {
        mp_raise_OSError(MP_EIO);
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_0(audio_play_start_obj, audio_play_start_fn);

static mp_obj_t audio_play_stop_fn(void) {
    if (nexusai_audio_play_stop() != 0) {
        mp_raise_OSError(MP_EIO);
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_0(audio_play_stop_obj, audio_play_stop_fn);

/* _audio.write_samples(data_bytes) -> int (frames written) */
static mp_obj_t audio_write_samples_fn(mp_obj_t data_obj) {
    mp_buffer_info_t buf;
    mp_get_buffer_raise(data_obj, &buf, MP_BUFFER_READ);
    int n = nexusai_audio_write_samples(
        (const unsigned char *)buf.buf,
        (unsigned int)buf.len
    );
    return mp_obj_new_int(n);
}
MP_DEFINE_CONST_FUN_OBJ_1(audio_write_samples_obj, audio_write_samples_fn);

/* _audio.record_start() / _audio.record_stop() */
static mp_obj_t audio_record_start_fn(void) {
    int rc = nexusai_audio_record_start();
    if (rc == -3) {
        /* Microphone policy (2026-12-02): switch off, no grant, or agent. */
        mp_raise_OSError(MP_EPERM);
    }
    if (rc != 0) {
        mp_raise_OSError(MP_EIO);
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_0(audio_record_start_obj, audio_record_start_fn);

static mp_obj_t audio_record_stop_fn(void) {
    if (nexusai_audio_record_stop() != 0) {
        mp_raise_OSError(MP_EIO);
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_0(audio_record_stop_obj, audio_record_stop_fn);

/* _audio.read_samples(max_bytes) -> bytes (PCM frames; may be empty) */
static mp_obj_t audio_read_samples_fn(mp_obj_t max_bytes_obj) {
    mp_int_t max_bytes = mp_obj_get_int(max_bytes_obj);
    if (max_bytes <= 0) {
        return mp_obj_new_bytes((const byte *)"", 0);
    }
    if (max_bytes > 0x10000) {
        /* Cap a single read at 64 KiB to bound MicroPython heap pressure. */
        max_bytes = 0x10000;
    }
    vstr_t vstr;
    vstr_init_len(&vstr, (size_t)max_bytes);
    int got = nexusai_audio_read_samples(
        (unsigned char *)vstr.buf,
        (unsigned int)max_bytes
    );
    /* The driver returns BYTES of PCM (2026-12-02). */
    size_t written = got < 0 ? 0 : (size_t)got;
    if (written > (size_t)max_bytes) written = (size_t)max_bytes;
    vstr.len = written;
    return mp_obj_new_bytes_from_vstr(&vstr);
}
MP_DEFINE_CONST_FUN_OBJ_1(audio_read_samples_obj, audio_read_samples_fn);

/* _audio.set_volume(level) -> True; level 0=max, 192=min */
static mp_obj_t audio_set_volume_fn(mp_obj_t level_obj) {
    if (nexusai_audio_set_volume((unsigned int)mp_obj_get_int(level_obj)) != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("set_volume: invalid level"));
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_1(audio_set_volume_obj, audio_set_volume_fn);

/* _audio.headphone_detected() -> bool */
static mp_obj_t audio_headphone_detected_fn(void) {
    return mp_obj_new_bool(nexusai_audio_headphone_detected() != 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(audio_headphone_detected_obj, audio_headphone_detected_fn);

/* _audio.say(text) -> int (48 kHz samples played).  On-device neural TTS
 * to the headphone jack (2026-12-01).  RuntimeError on failure. */
static mp_obj_t audio_say_fn(mp_obj_t text_obj) {
    audio_tick_refuse();
    size_t len;
    const char *text = mp_obj_str_get_data(text_obj, &len);
    int rc = nexusai_audio_say((const unsigned char *)text, (unsigned int)len);
    if (rc == -1) {
        mp_raise_ValueError(MP_ERROR_TEXT("_audio.say: text must be 1..4096 bytes of UTF-8"));
    } else if (rc == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_audio.say: voice pack unavailable"));
    } else if (rc < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_audio.say: synthesis or playback failed"));
    }
    return mp_obj_new_int(rc);
}
MP_DEFINE_CONST_FUN_OBJ_1(audio_say_obj, audio_say_fn);

/* _audio.say_live(text) -> bool (2026-12-13).  Synthesise and QUEUE the
 * audio; returns while it is still playing.  False = live playback is not
 * available on this board (use _audio.say).  One call renders about three
 * seconds of speech: pass short phrases. */
static mp_obj_t audio_say_live_fn(mp_obj_t text_obj) {
    audio_tick_refuse();
    size_t len;
    const char *text = mp_obj_str_get_data(text_obj, &len);
    int rc = nexusai_audio_say_live((const unsigned char *)text, (unsigned int)len);
    if (rc == -1) {
        mp_raise_ValueError(MP_ERROR_TEXT("_audio.say_live: text must be 1..4096 bytes of UTF-8"));
    } else if (rc == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_audio.say_live: voice pack unavailable"));
    } else if (rc < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_audio.say_live: synthesis failed (phrase too long?)"));
    }
    return mp_obj_new_bool(rc == 1);
}
MP_DEFINE_CONST_FUN_OBJ_1(audio_say_live_obj, audio_say_live_fn);

/* _audio.speaking() -> bool.  Queued speech is still being played. */
static mp_obj_t audio_speaking_fn(void) {
    return mp_obj_new_bool(nexusai_audio_live_speaking() != 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(audio_speaking_obj, audio_speaking_fn);

/* _audio.wait() -> None.  Block until queued speech has been heard. */
static mp_obj_t audio_wait_fn(void) {
    audio_tick_refuse();
    nexusai_audio_live_finish();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(audio_wait_obj, audio_wait_fn);

/* _audio.answer(system, user[, max_tokens=256[, speak=True]]) -> str
 * One answer from the LOCAL selected model, spoken phrase by phrase while it
 * is generated (2026-12-13).  The text may be PHI: returned only. */
static mp_obj_t audio_answer_fn(size_t n_args, const mp_obj_t *args) {
    size_t slen, ulen;
    const char *sys = mp_obj_str_get_data(args[0], &slen);
    const char *user = mp_obj_str_get_data(args[1], &ulen);
    unsigned int max_tokens = n_args > 2 ? (unsigned int)mp_obj_get_int(args[2]) : 256;
    int speak = n_args > 3 ? mp_obj_is_true(args[3]) : 1;
    vstr_t vstr;
    vstr_init_len(&vstr, 8192);
    audio_call_begin(n_args > 4 ? args[4] : mp_const_none);
    int rc = nexusai_audio_answer((const unsigned char *)sys, (unsigned int)slen,
                                  (const unsigned char *)user, (unsigned int)ulen,
                                  max_tokens, speak, (unsigned char *)vstr.buf, 8192);
    audio_call_end(&vstr);
    if (rc < 0) {
        vstr_clear(&vstr);
        switch (rc) {
            case -1: mp_raise_ValueError(MP_ERROR_TEXT("_audio.answer: empty or invalid text"));
            case -2: mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_audio.answer: a remote model is active; spoken words would leave the device"));
            case -3: mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_audio.answer: no local model is ready"));
            default: mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_audio.answer: the local model gave no answer"));
        }
    }
    vstr.len = (size_t)rc;
    return mp_obj_new_str_from_vstr(&vstr);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(audio_answer_obj, 2, 5, audio_answer_fn);

/* _audio.listen(path) -> str
 * _audio.listen(buffer[, rate=16000[, channels=1]]) -> str
 * Speech-to-text of a 16-bit PCM WAV file, or of audio in memory (a whole
 * WAV, or raw 16-bit LE PCM) for live capture with no file (2026-12-02).
 * First 30 s.  The text may be PHI: returned only, never logged. */
static mp_obj_t audio_listen_fn(size_t n_args, const mp_obj_t *args) {
    vstr_t vstr;
    vstr_init_len(&vstr, 4096);
    int rc;
    if (mp_obj_is_str(args[0])) {
        size_t plen;
        const char *path = mp_obj_str_get_data(args[0], &plen);
        /* No tick in the file form, but the same guard: the recogniser
         * must not be entered from inside another call's tick. */
        audio_call_begin(mp_const_none);
        rc = nexusai_audio_listen((const unsigned char *)path, (unsigned int)plen,
                                  (unsigned char *)vstr.buf, 4096);
        audio_call_end(&vstr);
    } else {
        mp_buffer_info_t bi;
        mp_obj_t tick = n_args > 3 ? args[3] : mp_const_none;
        /* With a tick, Python code runs while the kernel reads the audio.
         * A bytearray / array / memoryview can be resized or freed by that
         * code, which would leave the kernel reading freed memory
         * (2026-12-14, security review).  Only immutable `bytes` is read in
         * place; anything else is copied first.  `pcm` keeps the copy
         * reachable from this C frame for the whole call. */
        volatile mp_obj_t pcm = args[0];
        if (tick != mp_const_none && !mp_obj_is_type(args[0], &mp_type_bytes)) {
            mp_get_buffer_raise(args[0], &bi, MP_BUFFER_READ);
            pcm = mp_obj_new_bytes((const byte *)bi.buf, bi.len);
        }
        mp_get_buffer_raise(pcm, &bi, MP_BUFFER_READ);
        unsigned int rate = n_args > 1 ? (unsigned int)mp_obj_get_int(args[1]) : 16000;
        unsigned int ch = n_args > 2 ? (unsigned int)mp_obj_get_int(args[2]) : 1;
        audio_call_begin(tick);
        rc = nexusai_audio_listen_pcm((const unsigned char *)bi.buf, (unsigned int)bi.len,
                                      rate, ch, (unsigned char *)vstr.buf, 4096);
        audio_call_end(&vstr);
    }
    if (rc < 0) {
        vstr_clear(&vstr);
        switch (rc) {
            case -1:  mp_raise_ValueError(MP_ERROR_TEXT("_audio.listen: empty or invalid input"));
            case -2:  mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_audio.listen: no speech model loaded (listen load <lba>)"));
            case -3:  mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_audio.listen: busy"));
            case -4:  mp_raise_OSError(MP_ENOENT);
            case -5:  mp_raise_ValueError(MP_ERROR_TEXT("_audio.listen: unsupported audio format (16-bit PCM, 8-192 kHz, 1-8 channels)"));
            case -6:  mp_raise_ValueError(MP_ERROR_TEXT("_audio.listen: not a WAV file / too short"));
            case -7:  mp_raise_OSError(MP_ENOMEM);
            case -8:  mp_raise_type(&mp_type_KeyboardInterrupt);
            case -10: mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_audio.listen: this build has no speech recognition"));
            default:  mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_audio.listen: failed"));
        }
    }
    vstr.len = (size_t)rc;
    return mp_obj_new_str_from_vstr(&vstr);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(audio_listen_obj, 1, 4, audio_listen_fn);

/* _audio.rms(buf) -> int.  Root-mean-square of 16-bit LE PCM, for the
 * end-of-speech detector (audio.Endpointer, 2026-12-02): 50 calls a second
 * are too slow as Python loops on the device. */
static mp_obj_t audio_rms_fn(mp_obj_t buf_obj) {
    mp_buffer_info_t bi;
    mp_get_buffer_raise(buf_obj, &bi, MP_BUFFER_READ);
    size_t n = bi.len / 2;
    if (n == 0) {
        return MP_OBJ_NEW_SMALL_INT(0);
    }
    const unsigned char *p = (const unsigned char *)bi.buf;
    unsigned long long acc = 0;
    for (size_t i = 0; i < n; i++) {
        int v = (short)(p[2 * i] | (p[2 * i + 1] << 8));
        acc += (unsigned long long)(v * v);
    }
    unsigned long long mean = acc / n;
    /* Integer square root (no libm in the port). */
    unsigned long long r = 0, bit = 1ULL << 62;
    while (bit > mean) bit >>= 2;
    while (bit) {
        if (mean >= r + bit) { mean -= r + bit; r = (r >> 1) + bit; }
        else { r >>= 1; }
        bit >>= 2;
    }
    return MP_OBJ_NEW_SMALL_INT((mp_int_t)r);
}
MP_DEFINE_CONST_FUN_OBJ_1(audio_rms_obj, audio_rms_fn);

static const mp_rom_map_elem_t audio_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),            MP_ROM_QSTR(MP_QSTR__audio) },
    { MP_ROM_QSTR(MP_QSTR_probe),               MP_ROM_PTR(&audio_probe_obj) },
    { MP_ROM_QSTR(MP_QSTR_init),                MP_ROM_PTR(&audio_init_obj) },
    { MP_ROM_QSTR(MP_QSTR_state),               MP_ROM_PTR(&audio_state_obj) },
    { MP_ROM_QSTR(MP_QSTR_play_start),          MP_ROM_PTR(&audio_play_start_obj) },
    { MP_ROM_QSTR(MP_QSTR_play_stop),           MP_ROM_PTR(&audio_play_stop_obj) },
    { MP_ROM_QSTR(MP_QSTR_write_samples),       MP_ROM_PTR(&audio_write_samples_obj) },
    { MP_ROM_QSTR(MP_QSTR_record_start),        MP_ROM_PTR(&audio_record_start_obj) },
    { MP_ROM_QSTR(MP_QSTR_record_stop),         MP_ROM_PTR(&audio_record_stop_obj) },
    { MP_ROM_QSTR(MP_QSTR_read_samples),        MP_ROM_PTR(&audio_read_samples_obj) },
    { MP_ROM_QSTR(MP_QSTR_set_volume),          MP_ROM_PTR(&audio_set_volume_obj) },
    { MP_ROM_QSTR(MP_QSTR_headphone_detected),  MP_ROM_PTR(&audio_headphone_detected_obj) },
    { MP_ROM_QSTR(MP_QSTR_say),                 MP_ROM_PTR(&audio_say_obj) },
    { MP_ROM_QSTR(MP_QSTR_say_live),            MP_ROM_PTR(&audio_say_live_obj) },
    { MP_ROM_QSTR(MP_QSTR_wait),                MP_ROM_PTR(&audio_wait_obj) },
    { MP_ROM_QSTR(MP_QSTR_speaking),            MP_ROM_PTR(&audio_speaking_obj) },
    { MP_ROM_QSTR(MP_QSTR_answer),              MP_ROM_PTR(&audio_answer_obj) },
    { MP_ROM_QSTR(MP_QSTR_listen),              MP_ROM_PTR(&audio_listen_obj) },
    { MP_ROM_QSTR(MP_QSTR_rms),                 MP_ROM_PTR(&audio_rms_obj) },
};
static MP_DEFINE_CONST_DICT(audio_module_globals, audio_module_globals_table);

const mp_obj_module_t mp_module_audio = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&audio_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__audio, mp_module_audio);

// ─────────────────────────────────────────────────────────────────────────────
// _resource — RAM availability + admission probe (agent-accessible)
// ─────────────────────────────────────────────────────────────────────────────

extern void nexusai_resource_report(uint64_t *out);
extern uint32_t nexusai_resource_would_admit(uint64_t bytes);
extern uint32_t nexusai_resource_would_admit_cpu(uint32_t kind);

/* _resource.available() -> dict {total,used,free,available,committed,
 * largest_contig,pressure_pct,headroom, cpu_now,cpu_forecast,cpu_slope_micro}
 * (ints, bytes; pressure/cpu_* are 0..100; cpu_slope_micro is signed). */
static mp_obj_t resource_available_fn(void) {
    uint64_t v[11];
    nexusai_resource_report(v);
    static const char *const keys[11] = {
        "total", "used", "free", "available",
        "committed", "largest_contig", "pressure_pct", "headroom",
        "cpu_now", "cpu_forecast", "cpu_slope_micro"
    };
    mp_obj_t d = mp_obj_new_dict(11);
    for (int i = 0; i < 11; i++) {
        /* Range-checked small-int constructors. The *_from_ull/_ll big-int
         * fallbacks raise OverflowError UNCONDITIONALLY under
         * MICROPY_LONGINT_IMPL_NONE (this build); every value here (byte counts,
         * 0..100 percents, micro-slope) fits the 63-bit small int. */
        mp_obj_t val = (i == 10)
            ? mp_obj_new_int((mp_int_t)(int64_t)v[i]) /* signed slope */
            : mp_obj_new_int_from_uint((mp_uint_t)v[i]);
        mp_obj_dict_store(d, mp_obj_new_str(keys[i], strlen(keys[i])), val);
    }
    return d;
}
MP_DEFINE_CONST_FUN_OBJ_0(resource_available_obj, resource_available_fn);

/* _resource.can_fit(bytes) -> bool; non-reserving RAM pre-flight probe so the
 * agent can choose a smaller model before attempting a load. */
static mp_obj_t resource_can_fit_fn(mp_obj_t bytes_obj) {
    uint64_t bytes = (uint64_t)mp_obj_get_int_truncated(bytes_obj);
    return nexusai_resource_would_admit(bytes) ? mp_const_true : mp_const_false;
}
MP_DEFINE_CONST_FUN_OBJ_1(resource_can_fit_obj, resource_can_fit_fn);

/* _resource.can_launch(kind) -> bool; predictive CPU pre-flight. kind is one of
 * "agent_job","gui_app","model","pip","worker" (unknown -> agent_job cost). */
static mp_obj_t resource_can_launch_fn(mp_obj_t kind_obj) {
    const char *s = mp_obj_str_get_str(kind_obj);
    uint32_t k = 0; /* agent_job default */
    if (!strcmp(s, "gui_app")) k = 1;
    else if (!strcmp(s, "model")) k = 2;
    else if (!strcmp(s, "pip")) k = 3;
    else if (!strcmp(s, "worker")) k = 4;
    return nexusai_resource_would_admit_cpu(k) ? mp_const_true : mp_const_false;
}
MP_DEFINE_CONST_FUN_OBJ_1(resource_can_launch_obj, resource_can_launch_fn);

static const mp_rom_map_elem_t resource_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),  MP_ROM_QSTR(MP_QSTR__resource) },
    { MP_ROM_QSTR(MP_QSTR_available),  MP_ROM_PTR(&resource_available_obj) },
    { MP_ROM_QSTR(MP_QSTR_can_fit),    MP_ROM_PTR(&resource_can_fit_obj) },
    { MP_ROM_QSTR(MP_QSTR_can_launch), MP_ROM_PTR(&resource_can_launch_obj) },
};
static MP_DEFINE_CONST_DICT(resource_module_globals, resource_module_globals_table);

const mp_obj_module_t mp_module_resource = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&resource_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__resource, mp_module_resource);

// ─────────────────────────────────────────────────────────────────────────────
// _os — Native OS bindings
// ─────────────────────────────────────────────────────────────────────────────


extern int nexusai_fs_stat(const unsigned char *path, unsigned int path_len, bool *is_dir_out, unsigned int *size_out);
extern int nexusai_fs_write_precheck(const unsigned char *path, unsigned int path_len);
extern int nexusai_fs_mkdir(const unsigned char *path, unsigned int path_len);
extern int nexusai_fs_remove(const unsigned char *path, unsigned int path_len);
extern int nexusai_fs_write_file(const unsigned char *path, unsigned int path_len,
                                 const unsigned char *data, unsigned int data_len);

/* nexusai_fs_write_file result -> OSError(errno, reason) (2026-11-22, board
 * Text Log app "Save error: 5").  Every failure used to raise EIO, so a path
 * the FS ACL refuses, a missing folder and a card error printed the same
 * "5".  Codes are FS_WRITE_* in src/kernel/python.rs.  The reason is short
 * (GUI templates show str(e) cut to 60 chars) and never names the file;
 * e.errno stays args[0]. */
extern const unsigned char *nexusai_persistence_refusal_text(unsigned int *len);

/* Storage OFF (degraded final review m-3, 2026-11-27): EACCES with the very
 * text the console prints (persistence_policy::refusal_text), not "not
 * allowed here". */
static NORETURN void os_storage_off_raise(void) {
    unsigned int n = 0;
    const unsigned char *t = nexusai_persistence_refusal_text(&n);
    mp_obj_t args[2] = { MP_OBJ_NEW_SMALL_INT(MP_EACCES), mp_obj_new_str((const char *)t, n) };
    nlr_raise(mp_obj_new_exception_args(&mp_type_OSError, 2, args));
}

static NORETURN void os_write_raise(int rc) {
    int err = MP_EIO;
    const char *why = "write failed";
    if (rc == -8) {
        os_storage_off_raise();
    }
    switch (rc) {
        case -1: err = MP_EACCES; why = "not allowed here"; break;
        case -2: err = MP_ENOENT; why = "folder missing"; break;
        case -3: err = MP_EISDIR; why = "is a folder"; break;
        case -4: err = MP_ENOSPC; why = "storage full"; break;
        case -5: err = MP_ENODEV; why = "no storage"; break;
        case -7: err = MP_EINVAL; why = "bad file name"; break;
        default: break;
    }
    mp_obj_t args[2] = { MP_OBJ_NEW_SMALL_INT(err), mp_obj_new_str(why, strlen(why)) };
    nlr_raise(mp_obj_new_exception_args(&mp_type_OSError, 2, args));
}


extern int nexusai_fs_rename(const unsigned char *old_path, unsigned int old_len, const unsigned char *new_path, unsigned int new_len);
extern int nexusai_fs_copy(const unsigned char *old_path, unsigned int old_len, const unsigned char *new_path, unsigned int new_len);

extern int nexusai_fs_listdir(const unsigned char *path, unsigned int path_len, void *ctx, void *cb);

extern int nexusai_os_run(const unsigned char *cmd, size_t cmd_len,
                          unsigned char *out, size_t out_cap, size_t *out_written);

static void os_listdir_cb(void *ctx, const unsigned char *name, unsigned int name_len) {
    mp_obj_t list = (mp_obj_t)ctx;
    mp_obj_list_append(list, mp_obj_new_str((const char *)name, name_len));
}

static mp_obj_t os_listdir(mp_obj_t path_obj) {
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);

    mp_obj_t list = mp_obj_new_list(0, NULL);

    int rc = nexusai_fs_listdir((const unsigned char *)path, (unsigned int)path_len, (void *)list, (void *)os_listdir_cb);
    if (rc != 0) {
        mp_raise_OSError(MP_ENOENT);
    }
    return list;
}
MP_DEFINE_CONST_FUN_OBJ_1(os_listdir_obj, os_listdir);

static mp_obj_t os_rename(mp_obj_t old_obj, mp_obj_t new_obj) {
    size_t old_len, new_len;
    const char *old_path = mp_obj_str_get_data(old_obj, &old_len);
    const char *new_path = mp_obj_str_get_data(new_obj, &new_len);

    int rc = nexusai_fs_rename((const unsigned char *)old_path, (unsigned int)old_len,
                              (const unsigned char *)new_path, (unsigned int)new_len);
    if (rc != 0) {
        mp_raise_OSError(MP_ENOENT);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(os_rename_obj, os_rename);

static mp_obj_t os_copy(mp_obj_t old_obj, mp_obj_t new_obj) {
    size_t old_len, new_len;
    const char *old_path = mp_obj_str_get_data(old_obj, &old_len);
    const char *new_path = mp_obj_str_get_data(new_obj, &new_len);

    int rc = nexusai_fs_copy((const unsigned char *)old_path, (unsigned int)old_len,
                            (const unsigned char *)new_path, (unsigned int)new_len);
    if (rc != 0) {
        mp_raise_OSError(MP_ENOENT);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(os_copy_obj, os_copy);


static mp_obj_t os_stat(mp_obj_t path_obj) {
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);

    bool is_dir = false;
    unsigned int size = 0;

    int rc = nexusai_fs_stat((const unsigned char *)path, (unsigned int)path_len, &is_dir, &size);
    if (rc != 0) {
        mp_raise_OSError(MP_ENOENT);
    }

    mp_obj_t tuple[10] = {
        MP_OBJ_NEW_SMALL_INT(is_dir ? 0x4000 : 0x8000), // st_mode
        MP_OBJ_NEW_SMALL_INT(0), // st_ino
        MP_OBJ_NEW_SMALL_INT(0), // st_dev
        MP_OBJ_NEW_SMALL_INT(0), // st_nlink
        MP_OBJ_NEW_SMALL_INT(0), // st_uid
        MP_OBJ_NEW_SMALL_INT(0), // st_gid
        MP_OBJ_NEW_SMALL_INT(size), // st_size
        MP_OBJ_NEW_SMALL_INT(0), // st_atime
        MP_OBJ_NEW_SMALL_INT(0), // st_mtime
        MP_OBJ_NEW_SMALL_INT(0), // st_ctime
    };
    return mp_obj_new_tuple(10, tuple);
}
MP_DEFINE_CONST_FUN_OBJ_1(os_stat_obj, os_stat);

static mp_obj_t os_mkdir(mp_obj_t path_obj) {
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);

    int rc = nexusai_fs_mkdir((const unsigned char *)path, (unsigned int)path_len);
    if (rc != 0) {
        mp_raise_OSError(MP_EEXIST);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(os_mkdir_obj, os_mkdir);

static mp_obj_t os_remove(mp_obj_t path_obj) {
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);

    int rc = nexusai_fs_remove((const unsigned char *)path, (unsigned int)path_len);
    if (rc != 0) {
        mp_raise_OSError(MP_ENOENT);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(os_remove_obj, os_remove);

/* Read a whole file of the measured `size` into `v`.  A log in /var/log can
 * grow between the two calls (every file call writes an audit row): then it is
 * measured again, three times at most (2026-12-24).  0, or -2 larger than its
 * size or than `cap`, -1 any other failure; `v` is set up only for 0. */
static int fs_read_whole(const char *path, size_t path_len, unsigned int size,
                         size_t cap, vstr_t *v) {
    for (int again = 0;; ++again) {
        if (size > cap) {
            return -2;
        }
        vstr_init_len(v, size);
        unsigned int got = 0;
        int rc = nexusai_fs_read_file((const unsigned char *)path, (unsigned int)path_len,
                                      (unsigned char *)v->buf, (unsigned int)v->alloc, &got);
        if (rc == 0 && got <= cap) {
            v->len = got;
            return 0;
        }
        vstr_clear(v);
        if (rc == 0) {
            return -2;
        }
        bool is_dir = false;
        if (rc != -2 || again == 3) {
            return rc;
        }
        if (nexusai_fs_stat((const unsigned char *)path, (unsigned int)path_len, &is_dir, &size) != 0
            || is_dir) {
            return -1;
        }
    }
}

/* _os.read_text(path: str, max_bytes: int = 65536) -> str
 * Reads the file at `path` and returns its contents as a string. */
static mp_obj_t os_read_text(size_t n_args, const mp_obj_t *args) {
    size_t path_len;
    const char *path = mp_obj_str_get_data(args[0], &path_len);
    /* 2026-11-21 (QEMU storage run): the buffer is the file's own size.
     * It was 64 KiB by default and clamped to 1 MiB, and a larger file came
     * back as OSError(ENOENT) although it existed.  An explicit max_bytes
     * still bounds the read: a bigger file raises EFBIG.  Out of GC heap
     * raises MemoryError. */
    bool is_dir = false;
    unsigned int size = 0;
    if (nexusai_fs_stat((const unsigned char *)path, (unsigned int)path_len, &is_dir, &size) != 0
        || is_dir) {
        mp_raise_OSError(MP_ENOENT);
    }
    size_t most = SIZE_MAX;
    if (n_args >= 2) {
        mp_int_t cap = mp_obj_get_int(args[1]);
        if (cap < 0) {
            mp_raise_OSError(MP_EFBIG);
        }
        most = (size_t)cap;
    }
    vstr_t v;
    int rc = fs_read_whole(path, path_len, size, most, &v);
    if (rc != 0) {
        mp_raise_OSError(rc == -2 ? MP_EFBIG : MP_EIO);
    }
    return mp_obj_new_str_from_vstr(&v);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(os_read_text_obj, 1, 2, os_read_text);

/* _os.write_text(path: str, data: str) -> None
 * Replaces the file at `path` with `data`. Creates parents are NOT auto-made. */
static mp_obj_t os_write_text(mp_obj_t path_obj, mp_obj_t data_obj) {
    size_t path_len, data_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);
    const char *data = mp_obj_str_get_data(data_obj, &data_len);
    int rc = nexusai_fs_write_file((const unsigned char *)path, (unsigned int)path_len,
                                   (const unsigned char *)data, (unsigned int)data_len);
    if (rc != 0) {
        os_write_raise(rc);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(os_write_text_obj, os_write_text);

/* _os.run(cmd: str) -> (status:int, output:str)
 * Executes an OS command on behalf of the gated agent GUI session. Status:
 * 0 executed; raises ValueError otherwise (no session / re-entry / autonomy /
 * bad command). */
static mp_obj_t os_run(mp_obj_t cmd_obj) {
    size_t cmd_len;
    const char *cmd = mp_obj_str_get_data(cmd_obj, &cmd_len);
    size_t written = 0;
    int rc = nexusai_os_run((const unsigned char *)cmd, cmd_len,
                            (unsigned char *)nx_native_buf.os_run, sizeof(nx_native_buf.os_run), &written);
    if (rc == -1) { mp_raise_ValueError(MP_ERROR_TEXT("no active agent session")); }
    if (rc == -2) { mp_raise_ValueError(MP_ERROR_TEXT("blocked: interpreter/gui re-entry")); }
    if (rc == -3) { mp_raise_ValueError(MP_ERROR_TEXT("denied: autonomy tier")); }
    if (rc == -4) { mp_raise_ValueError(MP_ERROR_TEXT("bad command")); }
    mp_obj_t items[2];
    items[0] = mp_obj_new_int(rc);
    items[1] = mp_obj_new_str(nx_native_buf.os_run, written);
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_1(os_run_obj, os_run);


/* ──────────────────────────────────────────────────────────────────────────
 * open() — minimal whole-file file object for a MICROPY_PY_IO=0 port
 *
 * 2026-10-26 synthesis-gate follow-up (board transcripts 2026-10-25/26): the
 * stock MicroPython `open` builtin is compiled out with MICROPY_PY_IO=0, so
 * every generated or bundled script that used `with open(...)` died on a
 * terse NameError — and the synthesis review had to hard-reject open().
 * This is the gap-review-recommended middle path
 * (docs/superpowers/plans/2026-09-29-gap-agent-governance.md): a small file
 * object over the _os FFI, registered as a port builtin via
 * MICROPY_PORT_BUILTINS (mpconfigport.h) and as `_os.open`, WITHOUT enabling
 * py_io/VFS (extmod is deliberately excluded from this port).
 *
 * Semantics are whole-file: readable modes load the file at open() (sized
 * from the file, bounded by the GC heap since 2026-11-21); writable
 * modes accumulate in RAM and
 * flush via nexusai_fs_write_file() on flush()/close()/__exit__ — EFS2 has
 * no partial write, so append = preload + replace.  All writes still route
 * through the FsWrite capability gate and the operator FS ACL exactly like
 * _os.write_text; nothing here bypasses the audit path.
 * Modes: r/w/a/x with optional 'b' and/or '+' ('t' accepted as the default).
 * No seek/readline yet — add them here if a shim needs them.
 * ──────────────────────────────────────────────────────────────────────── */

#define NXFILE_READABLE 0x01
#define NXFILE_WRITABLE 0x02
#define NXFILE_BINARY   0x04
#define NXFILE_DIRTY    0x08
#define NXFILE_CLOSED   0x10

/* All members are GC-visible words (mp_obj_t / vstr_t / size_t), so the
 * conservative GC scans the buffer pointers on its own. */
typedef struct _nexusai_file_obj_t {
    mp_obj_base_t base;
    mp_obj_t path;   /* str */
    mp_obj_t rbuf;   /* str (text) or bytes (binary) when readable, else mp_const_none */
    vstr_t wbuf;     /* write accumulation (writable files) */
    size_t pos;      /* read cursor */
    uint8_t flags;
} nexusai_file_obj_t;

static nexusai_file_obj_t *file_get_open(mp_obj_t self_in, uint8_t need) {
    nexusai_file_obj_t *self = MP_OBJ_TO_PTR(self_in);
    if (self->flags & NXFILE_CLOSED) {
        mp_raise_ValueError(MP_ERROR_TEXT("I/O operation on closed file"));
    }
    if ((need & NXFILE_READABLE) && !(self->flags & NXFILE_READABLE)) {
        mp_raise_ValueError(MP_ERROR_TEXT("file not open for reading"));
    }
    if ((need & NXFILE_WRITABLE) && !(self->flags & NXFILE_WRITABLE)) {
        mp_raise_ValueError(MP_ERROR_TEXT("file not open for writing"));
    }
    return self;
}

static mp_obj_t file_read(size_t n_args, const mp_obj_t *args) {
    nexusai_file_obj_t *self = file_get_open(args[0], NXFILE_READABLE);
    size_t len;
    const char *data = mp_obj_str_get_data(self->rbuf, &len);
    size_t remaining = (self->pos < len) ? (len - self->pos) : 0;
    size_t n = remaining;
    if (n_args >= 2) {
        mp_int_t want = mp_obj_get_int(args[1]);
        if (want >= 0 && (size_t)want < n) {
            n = (size_t)want;
        }
    }
    const char *at = data + self->pos;
    self->pos += n;
    if (self->flags & NXFILE_BINARY) {
        return mp_obj_new_bytes((const byte *)at, n);
    }
    return mp_obj_new_str(at, n);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(file_read_obj, 1, 2, file_read);

static mp_obj_t file_write(mp_obj_t self_in, mp_obj_t data_obj) {
    nexusai_file_obj_t *self = file_get_open(self_in, NXFILE_WRITABLE);
    size_t len;
    const char *data = mp_obj_str_get_data(data_obj, &len);
    vstr_add_strn(&self->wbuf, data, len);
    self->flags |= NXFILE_DIRTY;
    return mp_obj_new_int_from_uint(len);
}
MP_DEFINE_CONST_FUN_OBJ_2(file_write_obj, file_write);

static mp_obj_t file_flush(mp_obj_t self_in) {
    nexusai_file_obj_t *self = file_get_open(self_in, NXFILE_WRITABLE);
    if (self->flags & NXFILE_DIRTY) {
        size_t path_len;
        const char *path = mp_obj_str_get_data(self->path, &path_len);
        int rc = nexusai_fs_write_file((const unsigned char *)path, (unsigned int)path_len,
                                       (const unsigned char *)self->wbuf.buf,
                                       (unsigned int)self->wbuf.len);
        if (rc != 0) {
            os_write_raise(rc);
        }
        self->flags &= ~NXFILE_DIRTY;
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(file_flush_obj, file_flush);

static mp_obj_t file_close(mp_obj_t self_in) {
    nexusai_file_obj_t *self = MP_OBJ_TO_PTR(self_in);
    if (!(self->flags & NXFILE_CLOSED)) {
        if ((self->flags & (NXFILE_WRITABLE | NXFILE_DIRTY)) ==
            (NXFILE_WRITABLE | NXFILE_DIRTY)) {
            file_flush(self_in);
        }
        self->flags |= NXFILE_CLOSED;
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(file_close_obj, file_close);

static mp_obj_t file_enter(mp_obj_t self_in) {
    file_get_open(self_in, 0);
    return self_in;
}
MP_DEFINE_CONST_FUN_OBJ_1(file_enter_obj, file_enter);

static mp_obj_t file_exit(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    file_close(args[0]);
    return mp_const_false; /* never suppress the body exception */
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(file_exit_obj, 4, 4, file_exit);

static const mp_rom_map_elem_t file_locals_dict_table[] = {
    { MP_ROM_QSTR(MP_QSTR_read),      MP_ROM_PTR(&file_read_obj) },
    { MP_ROM_QSTR(MP_QSTR_write),     MP_ROM_PTR(&file_write_obj) },
    { MP_ROM_QSTR(MP_QSTR_flush),     MP_ROM_PTR(&file_flush_obj) },
    { MP_ROM_QSTR(MP_QSTR_close),     MP_ROM_PTR(&file_close_obj) },
    { MP_ROM_QSTR(MP_QSTR___enter__), MP_ROM_PTR(&file_enter_obj) },
    { MP_ROM_QSTR(MP_QSTR___exit__),  MP_ROM_PTR(&file_exit_obj) },
};
static MP_DEFINE_CONST_DICT(file_locals_dict, file_locals_dict_table);

static MP_DEFINE_CONST_OBJ_TYPE(
    nexusai_file_type, MP_QSTR_file,
    MP_TYPE_FLAG_NONE,
    locals_dict, &file_locals_dict);

/* open(path, mode="r") — see the block comment above. */
static mp_obj_t os_open(size_t n_args, const mp_obj_t *args) {
    size_t path_len;
    const char *path = mp_obj_str_get_data(args[0], &path_len);
    const char *mode = "r";
    size_t mode_len = 1;
    if (n_args >= 2) {
        mode = mp_obj_str_get_data(args[1], &mode_len);
    }
    if (mode_len == 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("empty mode"));
    }
    uint8_t flags = 0;
    const char base = mode[0];
    bool plus = false;
    for (size_t i = 1; i < mode_len; i++) {
        if (mode[i] == 'b') {
            flags |= NXFILE_BINARY;
        } else if (mode[i] == '+') {
            plus = true;
        } else if (mode[i] == 't') {
            /* explicit text: the default, accept silently */
        } else {
            mp_raise_ValueError(MP_ERROR_TEXT("invalid mode"));
        }
    }
    switch (base) {
        case 'r': flags |= NXFILE_READABLE; break;
        case 'w':
        case 'a':
        case 'x': flags |= NXFILE_WRITABLE; break;
        default: mp_raise_ValueError(MP_ERROR_TEXT("invalid mode"));
    }
    if (plus) {
        flags |= NXFILE_READABLE | NXFILE_WRITABLE;
    }

    nexusai_file_obj_t *self = m_new_obj(nexusai_file_obj_t);
    memset(self, 0, sizeof(*self));
    self->base.type = &nexusai_file_type;
    self->flags = flags;
    self->path = args[0];
    self->rbuf = mp_const_none;

    /* Writable modes: check the target folder and the ACL now, not at
     * close() (2026-11-21, QEMU storage run: a missing parent folder came
     * back as OSError(EIO) from close() and nothing was saved). */
    if (flags & NXFILE_WRITABLE) {
        int pre = nexusai_fs_write_precheck((const unsigned char *)path, (unsigned int)path_len);
        if (pre == -2) {
            mp_raise_OSError(MP_ENOENT);
        }
        if (pre == -8) {
            os_storage_off_raise();
        }
        if (pre != 0) {
            mp_raise_OSError(MP_EACCES);
        }
    }

    /* Whole-file load / preload, sized from the file (2026-11-21: it was a
     * fixed 1 MiB buffer, so read() on anything larger raised EIO although
     * write() had no cap).  Bound = the GC heap: MemoryError if it does not
     * fit. */
    if (base == 'r' || base == 'a' || base == 'x' || plus) {
        bool is_dir = false;
        unsigned int size_out = 0;
        bool exists = nexusai_fs_stat((const unsigned char *)path, (unsigned int)path_len,
                                      &is_dir, &size_out) == 0 && !is_dir;
        if (base == 'x' && exists) {
            mp_raise_OSError(MP_EEXIST);
        }
        if (base == 'r' && !exists && !plus) {
            mp_raise_OSError(MP_ENOENT);
        }
        if (exists) {
            vstr_t v;
            if (fs_read_whole(path, path_len, size_out, SIZE_MAX, &v) != 0) {
                mp_raise_OSError(MP_EIO);
            }
            size_t got = v.len;
            bool preload = (flags & NXFILE_WRITABLE) && (base == 'a' || plus);
            /* 'a' and '+': the write buffer starts from the current content
             * (append = preload + replace; EFS2 has no partial write). */
            if (preload && (flags & NXFILE_READABLE)) {
                vstr_init(&self->wbuf, got + 32);
                vstr_add_strn(&self->wbuf, v.buf, got);
            }
            if (flags & NXFILE_READABLE) {
                /* Takes the vstr's buffer: no second copy of the file. */
                self->rbuf = (flags & NXFILE_BINARY)
                    ? mp_obj_new_bytes_from_vstr(&v)
                    : mp_obj_new_str_from_vstr(&v);
            } else if (preload) {
                self->wbuf = v;   /* 'a' only: move the loaded buffer in */
            } else {
                vstr_clear(&v);
            }
        }
    }
    if ((flags & NXFILE_WRITABLE) && self->wbuf.buf == NULL) {
        vstr_init(&self->wbuf, 64);
    }
    /* 'w'/'x' truncate/create even when nothing is written (CPython parity):
     * close() then writes the (possibly empty) accumulated buffer. */
    if ((flags & NXFILE_WRITABLE) && base != 'a' && !plus) {
        self->flags |= NXFILE_DIRTY;
    }
    return MP_OBJ_FROM_PTR(self);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(nexusai_open_obj, 1, 2, os_open);

static const mp_rom_map_elem_t os_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),     MP_ROM_QSTR(MP_QSTR__os) },
    { MP_ROM_QSTR(MP_QSTR_listdir),      MP_ROM_PTR(&os_listdir_obj) },
    { MP_ROM_QSTR(MP_QSTR_read_text),    MP_ROM_PTR(&os_read_text_obj) },
    { MP_ROM_QSTR(MP_QSTR_write_text),   MP_ROM_PTR(&os_write_text_obj) },
    { MP_ROM_QSTR(MP_QSTR_open),         MP_ROM_PTR(&nexusai_open_obj) },

    { MP_ROM_QSTR(MP_QSTR_rename),       MP_ROM_PTR(&os_rename_obj) },
    { MP_ROM_QSTR(MP_QSTR_copy),         MP_ROM_PTR(&os_copy_obj) },


    { MP_ROM_QSTR(MP_QSTR_stat),         MP_ROM_PTR(&os_stat_obj) },
    { MP_ROM_QSTR(MP_QSTR_mkdir),        MP_ROM_PTR(&os_mkdir_obj) },
    { MP_ROM_QSTR(MP_QSTR_remove),       MP_ROM_PTR(&os_remove_obj) },
    { MP_ROM_QSTR(MP_QSTR_rmdir),        MP_ROM_PTR(&os_remove_obj) },
    { MP_ROM_QSTR(MP_QSTR_run),          MP_ROM_PTR(&os_run_obj) },

};
MP_DEFINE_CONST_DICT(os_module_globals, os_module_globals_table);

const mp_obj_module_t mp_module__os = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&os_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__os, mp_module__os);

// ─────────────────────────────────────────────────────────────────────────────
// _net - live kernel network state for MicroPython scripts
// ─────────────────────────────────────────────────────────────────────────────

extern int nexusai_net_ip_address(unsigned char *out, unsigned int max_len);

/* _net.ip_address() -> str | None */
static mp_obj_t net_ip_address(void) {
    unsigned char out[16];
    int n = nexusai_net_ip_address(out, sizeof(out));
    if (n < 0) {
        mp_raise_OSError(MP_EIO);
    }
    if (n == 0) {
        return mp_const_none;
    }
    return mp_obj_new_str((const char *)out, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_0(net_ip_address_obj, net_ip_address);

static const mp_rom_map_elem_t net_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),    MP_ROM_QSTR(MP_QSTR__net)       },
    { MP_ROM_QSTR(MP_QSTR_ip_address),  MP_ROM_PTR(&net_ip_address_obj) },
};
MP_DEFINE_CONST_DICT(net_module_globals, net_module_globals_table);

const mp_obj_module_t mp_module__net = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&net_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__net, mp_module__net);

// ─────────────────────────────────────────────────────────────────────────────
// _graph — kernel graph core (CSR: topo/bfs/shortest_path) for scripts
// ─────────────────────────────────────────────────────────────────────────────

extern int nexusai_graph_build(unsigned int node_count, const unsigned int *edges,
                               unsigned int edge_count);
extern int nexusai_graph_topo(int handle, unsigned int *out, unsigned int out_cap);
extern int nexusai_graph_bfs(int handle, unsigned int start, unsigned int *out,
                             unsigned int out_cap);
extern int nexusai_graph_shortest_path(int handle, unsigned int start,
                                       unsigned int target, unsigned int *cost,
                                       unsigned int *out, unsigned int out_cap);
extern int nexusai_graph_free(int handle);

#define GRAPH_MAX_OUT 4096u

/* _graph.build(node_count, [(u, v, w), ...]) -> handle */
static mp_obj_t graph_build(mp_obj_t node_count_in, mp_obj_t edges_in) {
    mp_int_t node_count = mp_obj_get_int(node_count_in);
    size_t n_edges;
    mp_obj_t *items;
    mp_obj_get_array(edges_in, &n_edges, &items);
    unsigned int *flat = m_new(unsigned int, n_edges * 3);
    for (size_t i = 0; i < n_edges; i++) {
        size_t tlen;
        mp_obj_t *tup;
        mp_obj_get_array(items[i], &tlen, &tup);
        if (tlen != 3) {
            m_del(unsigned int, flat, n_edges * 3);
            mp_raise_ValueError(MP_ERROR_TEXT("edge must be (u, v, w)"));
        }
        flat[i * 3]     = (unsigned int)mp_obj_get_int(tup[0]);
        flat[i * 3 + 1] = (unsigned int)mp_obj_get_int(tup[1]);
        flat[i * 3 + 2] = (unsigned int)mp_obj_get_int(tup[2]);
    }
    int rc = nexusai_graph_build((unsigned int)node_count, flat,
                                 (unsigned int)n_edges);
    m_del(unsigned int, flat, n_edges * 3);
    if (rc == -1) mp_raise_ValueError(MP_ERROR_TEXT("graph table full"));
    if (rc == -2) mp_raise_ValueError(MP_ERROR_TEXT("edge node out of range"));
    if (rc < 0)   mp_raise_ValueError(MP_ERROR_TEXT("graph too large"));
    return MP_OBJ_NEW_SMALL_INT(rc);
}
MP_DEFINE_CONST_FUN_OBJ_2(graph_build_obj, graph_build);

static mp_obj_t graph_list_from(unsigned int *buf, int count) {
    mp_obj_t list = mp_obj_new_list(0, NULL);
    for (int i = 0; i < count; i++) {
        mp_obj_list_append(list, MP_OBJ_NEW_SMALL_INT(buf[i]));
    }
    return list;
}

/* _graph.topo(handle) -> [nodes] | raises ValueError on cycle */
static mp_obj_t graph_topo(mp_obj_t handle_in) {
    unsigned int *out = m_new(unsigned int, GRAPH_MAX_OUT);
    int rc = nexusai_graph_topo(mp_obj_get_int(handle_in), out, GRAPH_MAX_OUT);
    if (rc < 0) {
        /* Read the cycle witness before freeing `out` — the buffer is gone
         * after m_del. */
        unsigned int witness = out[0];
        m_del(unsigned int, out, GRAPH_MAX_OUT);
        if (rc == -4) {
            mp_raise_msg_varg(&mp_type_ValueError, MP_ERROR_TEXT("graph: cycle at node %u"),
                              witness);
        }
        if (rc == -5) mp_raise_ValueError(MP_ERROR_TEXT("graph: result exceeds GRAPH_MAX_OUT (4096)"));
        mp_raise_ValueError(MP_ERROR_TEXT("bad graph handle"));
    }
    mp_obj_t list = graph_list_from(out, rc);
    m_del(unsigned int, out, GRAPH_MAX_OUT);
    return list;
}
MP_DEFINE_CONST_FUN_OBJ_1(graph_topo_obj, graph_topo);

/* _graph.bfs(handle, start) -> [nodes in visit order] */
static mp_obj_t graph_bfs(mp_obj_t handle_in, mp_obj_t start_in) {
    unsigned int *out = m_new(unsigned int, GRAPH_MAX_OUT);
    int rc = nexusai_graph_bfs(mp_obj_get_int(handle_in),
                               (unsigned int)mp_obj_get_int(start_in),
                               out, GRAPH_MAX_OUT);
    if (rc < 0) {
        m_del(unsigned int, out, GRAPH_MAX_OUT);
        if (rc == -5) mp_raise_ValueError(MP_ERROR_TEXT("graph: result exceeds GRAPH_MAX_OUT (4096)"));
        mp_raise_ValueError(MP_ERROR_TEXT("bad handle or start"));
    }
    mp_obj_t list = graph_list_from(out, rc);
    m_del(unsigned int, out, GRAPH_MAX_OUT);
    return list;
}
MP_DEFINE_CONST_FUN_OBJ_2(graph_bfs_obj, graph_bfs);

/* _graph.shortest_path(handle, start, target) -> (cost, [nodes]) | None */
static mp_obj_t graph_shortest_path(mp_obj_t handle_in, mp_obj_t start_in,
                                    mp_obj_t target_in) {
    unsigned int *out = m_new(unsigned int, GRAPH_MAX_OUT);
    unsigned int cost = 0;
    int rc = nexusai_graph_shortest_path(mp_obj_get_int(handle_in),
                                         (unsigned int)mp_obj_get_int(start_in),
                                         (unsigned int)mp_obj_get_int(target_in),
                                         &cost, out, GRAPH_MAX_OUT);
    if (rc < 0) {
        m_del(unsigned int, out, GRAPH_MAX_OUT);
        if (rc == -5) mp_raise_ValueError(MP_ERROR_TEXT("graph: result exceeds GRAPH_MAX_OUT (4096)"));
        mp_raise_ValueError(MP_ERROR_TEXT("bad handle, start, or target"));
    }
    if (rc == 0) {
        m_del(unsigned int, out, GRAPH_MAX_OUT);
        return mp_const_none;
    }
    mp_obj_t items[2] = { mp_obj_new_int_from_uint(cost), graph_list_from(out, rc) };
    m_del(unsigned int, out, GRAPH_MAX_OUT);
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_3(graph_shortest_path_obj, graph_shortest_path);

/* _graph.free(handle) -> None */
static mp_obj_t graph_free_fn(mp_obj_t handle_in) {
    if (nexusai_graph_free(mp_obj_get_int(handle_in)) != 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("bad graph handle"));
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(graph_free_fn_obj, graph_free_fn);

static const mp_rom_map_elem_t graph_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),      MP_ROM_QSTR(MP_QSTR__graph)          },
    { MP_ROM_QSTR(MP_QSTR_build),         MP_ROM_PTR(&graph_build_obj)         },
    { MP_ROM_QSTR(MP_QSTR_topo),          MP_ROM_PTR(&graph_topo_obj)          },
    { MP_ROM_QSTR(MP_QSTR_bfs),           MP_ROM_PTR(&graph_bfs_obj)           },
    { MP_ROM_QSTR(MP_QSTR_shortest_path), MP_ROM_PTR(&graph_shortest_path_obj) },
    { MP_ROM_QSTR(MP_QSTR_free),          MP_ROM_PTR(&graph_free_fn_obj)       },
};
MP_DEFINE_CONST_DICT(graph_module_globals, graph_module_globals_table);

const mp_obj_module_t mp_module__graph = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&graph_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__graph, mp_module__graph);

// ─────────────────────────────────────────────────────────────────────────────
// _agent — OS agent bridge for Python scripts
// ─────────────────────────────────────────────────────────────────────────────

extern int nexusai_agent_run_command(const unsigned char *cmd, unsigned int cmd_len);
extern int nexusai_agent_ask(const unsigned char *prompt, unsigned int prompt_len,
                             unsigned char *out_buf, unsigned int out_buf_len);
extern int nexusai_check_manage_agents(void);

/* _agent.run(cmd: str) -> int (0 success, negative on denied/error) */
static mp_obj_t agent_run(mp_obj_t cmd_obj) {
    audio_tick_refuse();
    size_t cmd_len;
    const char *cmd = mp_obj_str_get_data(cmd_obj, &cmd_len);
    int rc = nexusai_agent_run_command((const unsigned char *)cmd, (unsigned int)cmd_len);
    return mp_obj_new_int(rc);
}
MP_DEFINE_CONST_FUN_OBJ_1(agent_run_obj, agent_run);

/* _agent.ask(prompt: str) -> str */
static mp_obj_t agent_ask(mp_obj_t prompt_obj) {
    audio_tick_refuse();
    size_t prompt_len;
    const char *prompt = mp_obj_str_get_data(prompt_obj, &prompt_len);
    unsigned char out[384];
    int n = nexusai_agent_ask((const unsigned char *)prompt, (unsigned int)prompt_len,
                              out, (unsigned int)sizeof(out));
    if (n < 0) {
        return mp_obj_new_str("agent: unavailable", 17);
    }
    return mp_obj_new_str((const char *)out, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_1(agent_ask_obj, agent_ask);

/* _agent.can_manage() -> bool
 * True if the caller holds Permission::ManageAgents (today: kernel-trust → always true). */
static mp_obj_t agent_can_manage(void) {
    return mp_obj_new_bool(nexusai_check_manage_agents() != 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(agent_can_manage_obj, agent_can_manage);

static const mp_rom_map_elem_t agent_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),   MP_ROM_QSTR(MP_QSTR__agent)          },
    { MP_ROM_QSTR(MP_QSTR_run),        MP_ROM_PTR(&agent_run_obj)            },
    { MP_ROM_QSTR(MP_QSTR_ask),        MP_ROM_PTR(&agent_ask_obj)            },
    { MP_ROM_QSTR(MP_QSTR_can_manage), MP_ROM_PTR(&agent_can_manage_obj)     },
};
MP_DEFINE_CONST_DICT(agent_module_globals, agent_module_globals_table);

const mp_obj_module_t mp_module__agent = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&agent_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__agent, mp_module__agent);

// ─────────────────────────────────────────────────────────────────────────────
// _llm — Cloud LLM bridge (Azure OpenAI / OpenAI) used by agent_os.py
// ─────────────────────────────────────────────────────────────────────────────

extern int nexusai_llm_chat(const unsigned char *sys_ptr, unsigned int sys_len,
                            const unsigned char *user_ptr, unsigned int user_len,
                            unsigned int max_tokens,
                            unsigned char *out_buf, unsigned int out_buf_len);

extern int nexusai_llm_vision_chat(const unsigned char *sys_ptr, unsigned int sys_len,
                                   const unsigned char *user_ptr, unsigned int user_len,
                                   const unsigned char *image_ptr, unsigned int image_len,
                                   const unsigned char *mime_ptr, unsigned int mime_len,
                                   unsigned int max_tokens,
                                   unsigned char *out_buf, unsigned int out_buf_len);

extern int nexusai_llm_set_host(const unsigned char *host_ptr, unsigned int host_len,
                                const unsigned char *ip_ptr, unsigned int ip_len);

extern int nexusai_llm_set_priority(unsigned int value);

/* Returns 1 if the remote LLM endpoint is configured AND the runtime
 * priority permits the dispatcher to route remote; 0 otherwise.  Lets
 * agent_os.py pick the structured-CoT system prompt only when the
 * remote model will actually run it. */
extern int nexusai_llm_is_remote_active(void);

/* _llm.chat(user: str) -> str  (short local reply, 64 tokens)
 * _llm.chat(system: str, user: str, max_tokens: int = 2048, tick=None) -> str
 *
 * tick (2026-12-14): a callable the kernel calls between two tokens of a
 * LOCAL answer, so other asyncio tasks run while the model writes.  The
 * same protected-call rules as the voice calls (audio_call_begin): a tick
 * that raises stops the answer and the exception is re-raised here, and a
 * model or voice call from inside a tick is refused ("busy").  A remote
 * call is one blocking network exchange and never ticks.
 *
 * Returns the model's reply text. On failure raises RuntimeError with one of:
 *   "_llm.chat: not configured"  (no API key / endpoint)
 *   "_llm.chat: call failed"     (network / parse error)
 *   "_llm.chat: this app holds patient records; ..."  (`records.ask`
 *                                 answered it and a remote model is active)
 *   "_llm.chat: invalid input"   (invalid Python argument / utf-8 / pointer)
 *
 * Buffer is 8 KiB — enough for a single MicroPython tool source. Caller can
 * lower max_tokens to fit smaller budgets.
 */
static mp_obj_t llm_chat(size_t n_args, const mp_obj_t *args) {
    size_t sys_len = 0, user_len;
    const char *sys_str;
    const char *user_str;
    unsigned int max_tokens;
    if (n_args == 1) {
        sys_str = "You are a helpful assistant.";
        sys_len = strlen(sys_str);
        user_str = mp_obj_str_get_data(args[0], &user_len);
        // The one-argument convenience form must return promptly on the
        // Orange Pi's local 7 tok/s path.  Callers needing a longer answer
        // can use the explicit three-argument form below.
        max_tokens = 64u;
    } else {
        sys_str = mp_obj_str_get_data(args[0], &sys_len);
        user_str = mp_obj_str_get_data(args[1], &user_len);
        max_tokens = (n_args >= 3) ? (unsigned int)mp_obj_get_int(args[2]) : 2048u;
    }
    audio_call_begin(n_args >= 4 ? args[3] : mp_const_none);
    int n = nexusai_llm_chat((const unsigned char *)sys_str, (unsigned int)sys_len,
                             (const unsigned char *)user_str, (unsigned int)user_len,
                             max_tokens, nx_native_buf.llm_chat, (unsigned int)sizeof(nx_native_buf.llm_chat));
    audio_call_end(NULL);
    if (n == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.chat: not configured"));
    }
    if (n == -3) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.chat: call failed"));
    }
    if (n == -6) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.chat: this app holds patient records; a remote model may not be used"));
    }
    if (n < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.chat: invalid input"));
    }
    return mp_obj_new_str((const char *)nx_native_buf.llm_chat, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(llm_chat_obj, 1, 4, llm_chat);

/* _llm.is_remote_active() -> bool */
static mp_obj_t llm_is_remote_active(void) {
    return mp_obj_new_bool(nexusai_llm_is_remote_active() != 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(llm_is_remote_active_obj, llm_is_remote_active);

/* _llm.vision_chat(system: str, user: str, image: bytes, mime: str,
 *                  max_tokens: int = 1024) -> str
 *
 * Multimodal chat: sends a system+user prompt PLUS an inline image to
 * a vision-capable remote deployment (GPT-4o, GPT-4 Turbo Vision,
 * GPT-5 multimodal).  Returns the model's reply text.
 *
 * Image bytes can come from `_camera.capture()`, `open(path,'rb').read()`,
 * or any in-memory pipeline that produces a JPEG / PNG / GIF / WebP
 * buffer.  `mime` MUST be one of "image/jpeg" | "image/png" |
 * "image/gif" | "image/webp" (the four formats OpenAI Vision accepts).
 *
 * Raises RuntimeError on failure:
 *   "_llm.vision_chat: not configured"     (no remote / priority blocks)
 *   "_llm.vision_chat: call failed"        (network / parse error)
 *   "_llm.vision_chat: invalid image"      (empty / too large / bad MIME)
 *   "_llm.vision_chat: invalid input"      (utf-8 / pointer)
 *   "_llm.vision_chat: permission denied"  (sandbox NetworkOut)
 */
static mp_obj_t llm_vision_chat(size_t n_args, const mp_obj_t *args) {
    audio_tick_refuse();
    size_t sys_len, user_len, image_len, mime_len;
    const char *sys_str   = mp_obj_str_get_data(args[0], &sys_len);
    const char *user_str  = mp_obj_str_get_data(args[1], &user_len);
    /* `image` is expected to be bytes/bytearray — mp_obj_str_get_data
     * accepts both str and bytes; binary data via bytes() is fine. */
    const char *image_buf = mp_obj_str_get_data(args[2], &image_len);
    const char *mime_str  = mp_obj_str_get_data(args[3], &mime_len);
    unsigned int max_tokens = (n_args >= 5) ? (unsigned int)mp_obj_get_int(args[4]) : 1024u;
    int n = nexusai_llm_vision_chat((const unsigned char *)sys_str, (unsigned int)sys_len,
                                    (const unsigned char *)user_str, (unsigned int)user_len,
                                    (const unsigned char *)image_buf, (unsigned int)image_len,
                                    (const unsigned char *)mime_str, (unsigned int)mime_len,
                                    max_tokens, nx_native_buf.llm_vision, (unsigned int)sizeof(nx_native_buf.llm_vision));
    if (n == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.vision_chat: not configured"));
    }
    if (n == -3) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.vision_chat: call failed"));
    }
    if (n == -4) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.vision_chat: invalid image"));
    }
    if (n == -5) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.vision_chat: permission denied"));
    }
    if (n == -6) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.vision_chat: this app holds patient records; a remote model may not be used"));
    }
    if (n < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.vision_chat: invalid input"));
    }
    return mp_obj_new_str((const char *)nx_native_buf.llm_vision, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(llm_vision_chat_obj, 4, 5, llm_vision_chat);

/* _llm.set_host(hostname: str, ip: str = "") -> None
 *
 * Repoints the remote LLM endpoint at a different hostname (and
 * optionally pins a post-resolution IP literal "a.b.c.d" for private
 * VNET deployments).  Preserves deployment, api_version, api_key,
 * and provider — only the host changes.  DNS cache is invalidated
 * automatically so the next call re-resolves.
 *
 * Requires the calling sandbox session to hold Capability::RbacChange
 * (admin-level by default).  Endpoint redirection moves PHI-bearing
 * traffic, so the gating matches the threat model: a low-trust script
 * should not be able to silently swap the LLM endpoint.
 *
 * Raises RuntimeError per stable failure stage:
 *   "_llm.set_host: invalid input"      (utf-8 / pointer)
 *   "_llm.set_host: invalid host"       (hostname syntactic check)
 *   "_llm.set_host: invalid ip"         (a.b.c.d parse failure)
 *   "_llm.set_host: config missing"     (run `llm remote configure` first)
 *   "_llm.set_host: permission denied"  (sandbox RbacChange)
 */
static mp_obj_t llm_set_host(size_t n_args, const mp_obj_t *args) {
    audio_tick_refuse();
    size_t host_len, ip_len = 0;
    const char *host_str = mp_obj_str_get_data(args[0], &host_len);
    const char *ip_str   = (n_args >= 2) ? mp_obj_str_get_data(args[1], &ip_len) : NULL;
    int rc = nexusai_llm_set_host((const unsigned char *)host_str, (unsigned int)host_len,
                                  (const unsigned char *)ip_str,   (unsigned int)ip_len);
    if (rc == -1) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.set_host: invalid input"));
    }
    if (rc == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.set_host: invalid host"));
    }
    if (rc == -3) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.set_host: invalid ip"));
    }
    if (rc == -4) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.set_host: config missing"));
    }
    if (rc == -5) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.set_host: permission denied"));
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(llm_set_host_obj, 1, 2, llm_set_host);

/* _llm.set_priority(value) -> None
 *
 * Sets the chat-routing priority.  `value` can be either:
 *   * int 0..=3 — direct (RemoteFirst=0, LocalFirst=1, RemoteOnly=2, LocalOnly=3)
 *   * str       — "remote-first" | "local-first" | "remote-only" | "local-only"
 *
 * Raises ValueError for unknown strings, RuntimeError for runtime
 * not-initialised or permission denied.
 */
static mp_obj_t llm_set_priority(mp_obj_t value_obj) {
    audio_tick_refuse();
    unsigned int value;
    if (mp_obj_is_int(value_obj)) {
        value = (unsigned int)mp_obj_get_int(value_obj);
    } else {
        size_t s_len;
        const char *s = mp_obj_str_get_data(value_obj, &s_len);
        if      (s_len ==12 && memcmp(s,"remote-first",12)==0) value = 0;
        else if (s_len ==11 && memcmp(s,"local-first",11)==0)  value = 1;
        else if (s_len ==11 && memcmp(s,"remote-only",11)==0)  value = 2;
        else if (s_len ==10 && memcmp(s,"local-only",10)==0)   value = 3;
        else {
            mp_raise_ValueError(MP_ERROR_TEXT("_llm.set_priority: unknown value"));
        }
    }
    int rc = nexusai_llm_set_priority(value);
    if (rc == -1) {
        mp_raise_ValueError(MP_ERROR_TEXT("_llm.set_priority: value out of range"));
    }
    if (rc == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.set_priority: runtime not initialised"));
    }
    if (rc == -5) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_llm.set_priority: permission denied"));
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(llm_set_priority_obj, llm_set_priority);

static const mp_rom_map_elem_t llm_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),         MP_ROM_QSTR(MP_QSTR__llm)             },
    { MP_ROM_QSTR(MP_QSTR_chat),             MP_ROM_PTR(&llm_chat_obj)             },
    { MP_ROM_QSTR(MP_QSTR_vision_chat),      MP_ROM_PTR(&llm_vision_chat_obj)      },
    { MP_ROM_QSTR(MP_QSTR_set_host),         MP_ROM_PTR(&llm_set_host_obj)         },
    { MP_ROM_QSTR(MP_QSTR_set_priority),     MP_ROM_PTR(&llm_set_priority_obj)     },
    { MP_ROM_QSTR(MP_QSTR_is_remote_active), MP_ROM_PTR(&llm_is_remote_active_obj) },
};
MP_DEFINE_CONST_DICT(llm_module_globals, llm_module_globals_table);

const mp_obj_module_t mp_module__llm = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&llm_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__llm, mp_module__llm);

// ─────────────────────────────────────────────────────────────────────────────
// _omop — OMOP CDM v5.4 clinical analytics row builders
// ─────────────────────────────────────────────────────────────────────────────

extern long long nexusai_omop_gender_concept_id(const unsigned char *code_ptr,
                                                unsigned int code_len);
extern long long nexusai_omop_loinc_concept_id(const unsigned char *code_ptr,
                                               unsigned int code_len);
extern long long nexusai_omop_unit_concept_id(const unsigned char *unit_ptr,
                                              unsigned int unit_len);
extern long long nexusai_omop_icd10cm_concept_id(const unsigned char *code_ptr,
                                                 unsigned int code_len);
extern long long nexusai_omop_snomed_condition_concept_id(const unsigned char *code_ptr,
                                                          unsigned int code_len);
extern int nexusai_omop_fhir_condition_to_condition_occurrence_json(
    long long condition_occurrence_id, long long person_id,
    const unsigned char *code_ptr, unsigned int code_len,
    const unsigned char *code_system_ptr, unsigned int code_system_len,
    const unsigned char *start_date_ptr, unsigned int start_date_len,
    const unsigned char *end_date_ptr, unsigned int end_date_len,
    unsigned char *out_buf, unsigned int out_buf_len);
extern long long nexusai_omop_rxnorm_concept_id(const unsigned char *rxcui_ptr,
                                                unsigned int rxcui_len);
extern int nexusai_omop_ddl_all_postgres(unsigned char *out_buf, unsigned int out_buf_len);
extern int nexusai_omop_ddl_foreign_keys_postgres(unsigned char *out_buf, unsigned int out_buf_len);
extern int nexusai_omop_fhir_medication_to_drug_exposure_json(
    long long drug_exposure_id, long long person_id,
    const unsigned char *code_ptr, unsigned int code_len,
    const unsigned char *code_system_ptr, unsigned int code_system_len,
    const unsigned char *start_date_ptr, unsigned int start_date_len,
    const unsigned char *end_date_ptr, unsigned int end_date_len,
    int days_supply,
    unsigned char *out_buf, unsigned int out_buf_len);
extern int nexusai_omop_fhir_patient_to_person_json(long long person_id,
                                                    const unsigned char *fhir_id_ptr, unsigned int fhir_id_len,
                                                    const unsigned char *gender_ptr, unsigned int gender_len,
                                                    int year_of_birth,
                                                    unsigned char *out_buf, unsigned int out_buf_len);
extern int nexusai_omop_fhir_observation_to_measurement_json(long long measurement_id,
                                                             long long person_id,
                                                             const unsigned char *code_ptr, unsigned int code_len,
                                                             const unsigned char *code_system_ptr, unsigned int code_system_len,
                                                             unsigned int value_present, unsigned long long value_bits,
                                                             const unsigned char *unit_ptr, unsigned int unit_len,
                                                             const unsigned char *date_ptr, unsigned int date_len,
                                                             unsigned char *out_buf, unsigned int out_buf_len);

/* _omop.gender_concept_id(code: str) -> int
 *
 * Look up an OMOP gender concept_id from a FHIR-style code.
 *   "male"    -> 8507
 *   "female"  -> 8532
 *   else      -> 0  (UNKNOWN)
 */
static mp_obj_t omop_gender_concept_id(mp_obj_t code_obj) {
    size_t code_len;
    const char *code_str = mp_obj_str_get_data(code_obj, &code_len);
    long long id = nexusai_omop_gender_concept_id((const unsigned char *)code_str,
                                                   (unsigned int)code_len);
    return mp_obj_new_int_from_ll(id);
}
MP_DEFINE_CONST_FUN_OBJ_1(omop_gender_concept_id_obj, omop_gender_concept_id);

/* _omop.loinc_concept_id(code: str) -> int
 *
 * Look up an OMOP measurement_concept_id from a LOINC code via the
 * bundled subset (~22 common clinical-device codes).  Returns 0 on
 * miss — caller should preserve the LOINC code in source_value so an
 * OMOP loader can resolve via Athena.
 */
static mp_obj_t omop_loinc_concept_id(mp_obj_t code_obj) {
    size_t code_len;
    const char *code_str = mp_obj_str_get_data(code_obj, &code_len);
    long long id = nexusai_omop_loinc_concept_id((const unsigned char *)code_str,
                                                  (unsigned int)code_len);
    return mp_obj_new_int_from_ll(id);
}
MP_DEFINE_CONST_FUN_OBJ_1(omop_loinc_concept_id_obj, omop_loinc_concept_id);

/* _omop.unit_concept_id(unit: str) -> int
 *
 * Look up an OMOP unit_concept_id from a unit string via the bundled
 * subset (mmHg, kg/m2, mg/dL, etc.).  Returns 0 on miss.
 */
static mp_obj_t omop_unit_concept_id(mp_obj_t unit_obj) {
    size_t unit_len;
    const char *unit_str = mp_obj_str_get_data(unit_obj, &unit_len);
    long long id = nexusai_omop_unit_concept_id((const unsigned char *)unit_str,
                                                 (unsigned int)unit_len);
    return mp_obj_new_int_from_ll(id);
}
MP_DEFINE_CONST_FUN_OBJ_1(omop_unit_concept_id_obj, omop_unit_concept_id);

/* _omop.icd10cm_concept_id(code: str) -> int
 *
 * Look up an OMOP condition_concept_id from an ICD-10-CM code via
 * the bundled subset (~25 high-prevalence codes).  Returns 0 on miss.
 */
static mp_obj_t omop_icd10cm_concept_id(mp_obj_t code_obj) {
    size_t code_len;
    const char *code_str = mp_obj_str_get_data(code_obj, &code_len);
    long long id = nexusai_omop_icd10cm_concept_id((const unsigned char *)code_str,
                                                    (unsigned int)code_len);
    return mp_obj_new_int_from_ll(id);
}
MP_DEFINE_CONST_FUN_OBJ_1(omop_icd10cm_concept_id_obj, omop_icd10cm_concept_id);

/* _omop.snomed_condition_concept_id(code: str) -> int
 *
 * Look up an OMOP condition_concept_id from a SNOMED-CT code via
 * the bundled subset.  Returns 0 on miss.
 */
static mp_obj_t omop_snomed_condition_concept_id(mp_obj_t code_obj) {
    size_t code_len;
    const char *code_str = mp_obj_str_get_data(code_obj, &code_len);
    long long id = nexusai_omop_snomed_condition_concept_id((const unsigned char *)code_str,
                                                             (unsigned int)code_len);
    return mp_obj_new_int_from_ll(id);
}
MP_DEFINE_CONST_FUN_OBJ_1(omop_snomed_condition_concept_id_obj, omop_snomed_condition_concept_id);

/* _omop.fhir_condition_to_condition_occurrence_json(
 *     condition_occurrence_id, person_id, code, code_system,
 *     start_date, end_date) -> str
 *
 * Build an OMOP ConditionOccurrence JSON row from FHIR Condition inputs.
 * `end_date` may be None for active/ongoing conditions.  Returns the
 * JSON row ready to append to condition_occurrence.jsonl.
 */
static mp_obj_t omop_fhir_condition_to_condition_occurrence(size_t n_args, const mp_obj_t *args) {
    long long condition_occurrence_id = mp_obj_get_int(args[0]);
    long long person_id               = mp_obj_get_int(args[1]);
    size_t code_len, sys_len, start_len, end_len = 0;
    const char *code        = mp_obj_str_get_data(args[2], &code_len);
    const char *code_system = mp_obj_str_get_data(args[3], &sys_len);
    const char *start_date  = mp_obj_str_get_data(args[4], &start_len);
    const char *end_date    = NULL;
    if (args[5] != mp_const_none) {
        end_date = mp_obj_str_get_data(args[5], &end_len);
    }
    int n = nexusai_omop_fhir_condition_to_condition_occurrence_json(
        condition_occurrence_id, person_id,
        (const unsigned char *)code,        (unsigned int)code_len,
        (const unsigned char *)code_system, (unsigned int)sys_len,
        (const unsigned char *)start_date,  (unsigned int)start_len,
        (const unsigned char *)end_date,    (unsigned int)end_len,
        nx_native_buf.omop_condition, (unsigned int)sizeof(nx_native_buf.omop_condition));
    if (n == -1) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_condition_to_condition_occurrence_json: invalid input"));
    }
    if (n == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_condition_to_condition_occurrence_json: output overflow"));
    }
    if (n < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_condition_to_condition_occurrence_json: failed"));
    }
    return mp_obj_new_str((const char *)nx_native_buf.omop_condition, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(omop_fhir_condition_to_condition_occurrence_obj, 6, 6, omop_fhir_condition_to_condition_occurrence);

/* _omop.rxnorm_concept_id(code: str) -> int
 *
 * Look up an OMOP drug_concept_id from an RxNorm ingredient code via
 * the bundled subset (~21 highest-prescribed ingredients).
 * Returns 0 on miss.
 */
static mp_obj_t omop_rxnorm_concept_id(mp_obj_t code_obj) {
    size_t code_len;
    const char *code_str = mp_obj_str_get_data(code_obj, &code_len);
    long long id = nexusai_omop_rxnorm_concept_id((const unsigned char *)code_str,
                                                   (unsigned int)code_len);
    return mp_obj_new_int_from_ll(id);
}
MP_DEFINE_CONST_FUN_OBJ_1(omop_rxnorm_concept_id_obj, omop_rxnorm_concept_id);

/* _omop.fhir_medication_to_drug_exposure_json(
 *     drug_exposure_id, person_id, code, code_system,
 *     start_date, end_date, days_supply) -> str
 *
 * Build an OMOP DrugExposure JSON row from a FHIR MedicationStatement /
 * MedicationRequest.  `end_date` may be None (single-dose; defaults to
 * start_date).  `days_supply` may be None (surfaces as NULL).
 */
static mp_obj_t omop_fhir_medication_to_drug_exposure(size_t n_args, const mp_obj_t *args) {
    long long drug_exposure_id = mp_obj_get_int(args[0]);
    long long person_id        = mp_obj_get_int(args[1]);
    size_t code_len, sys_len, start_len, end_len = 0;
    const char *code        = mp_obj_str_get_data(args[2], &code_len);
    const char *code_system = mp_obj_str_get_data(args[3], &sys_len);
    const char *start_date  = mp_obj_str_get_data(args[4], &start_len);
    const char *end_date    = NULL;
    if (args[5] != mp_const_none) {
        end_date = mp_obj_str_get_data(args[5], &end_len);
    }
    int days_supply = -1;
    if (args[6] != mp_const_none) {
        days_supply = mp_obj_get_int(args[6]);
    }
    int n = nexusai_omop_fhir_medication_to_drug_exposure_json(
        drug_exposure_id, person_id,
        (const unsigned char *)code,        (unsigned int)code_len,
        (const unsigned char *)code_system, (unsigned int)sys_len,
        (const unsigned char *)start_date,  (unsigned int)start_len,
        (const unsigned char *)end_date,    (unsigned int)end_len,
        days_supply,
        nx_native_buf.omop_drug, (unsigned int)sizeof(nx_native_buf.omop_drug));
    if (n == -1) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_medication_to_drug_exposure_json: invalid input"));
    }
    if (n == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_medication_to_drug_exposure_json: output overflow"));
    }
    if (n < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_medication_to_drug_exposure_json: failed"));
    }
    return mp_obj_new_str((const char *)nx_native_buf.omop_drug, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(omop_fhir_medication_to_drug_exposure_obj, 7, 7, omop_fhir_medication_to_drug_exposure);

/* _omop.ddl_all_postgres() -> str
 *
 * Emit the full PostgreSQL DDL (10 CREATE TABLE statements covering
 * the 8 base + 2 derived OMOP tables).  Operator workflow:
 *   import _omop
 *   open("/tmp/cdm.sql","w").write(_omop.ddl_all_postgres())
 *   # then: psql nexusai_omop -f /tmp/cdm.sql
 */
static mp_obj_t omop_ddl_all_postgres(void) {
    int n = nexusai_omop_ddl_all_postgres(nx_native_buf.omop_ddl, (unsigned int)sizeof(nx_native_buf.omop_ddl));
    if (n == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.ddl_all_postgres: output overflow"));
    }
    if (n < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.ddl_all_postgres: failed"));
    }
    return mp_obj_new_str((const char *)nx_native_buf.omop_ddl, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_0(omop_ddl_all_postgres_obj, omop_ddl_all_postgres);

/* _omop.ddl_foreign_keys_postgres() -> str
 *
 * Emit the OMOP foreign-key constraints (separate from the table
 * DDL so operators can defer FKs until after bulk loading JSONL rows
 * — the standard OHDSI pattern).
 */
static mp_obj_t omop_ddl_foreign_keys_postgres(void) {
    int n = nexusai_omop_ddl_foreign_keys_postgres(nx_native_buf.omop_ddl_fk, (unsigned int)sizeof(nx_native_buf.omop_ddl_fk));
    if (n == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.ddl_foreign_keys_postgres: output overflow"));
    }
    if (n < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.ddl_foreign_keys_postgres: failed"));
    }
    return mp_obj_new_str((const char *)nx_native_buf.omop_ddl_fk, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_0(omop_ddl_foreign_keys_postgres_obj, omop_ddl_foreign_keys_postgres);

/* _omop.fhir_patient_to_person_json(person_id, fhir_id, gender, year_of_birth) -> str
 *
 * Build an OMOP Person JSON row from FHIR Patient inputs.  Returns the
 * JSON string ready to append to person.jsonl.  All fields preserved
 * verbatim in the source_value columns so the OMOP loader can re-derive
 * standard mappings via Athena if needed.
 *
 * Raises RuntimeError on invalid input or buffer overflow.
 */
static mp_obj_t omop_fhir_patient_to_person(size_t n_args, const mp_obj_t *args) {
    long long person_id = mp_obj_get_int(args[0]);
    size_t id_len, gender_len;
    const char *fhir_id = mp_obj_str_get_data(args[1], &id_len);
    const char *gender = mp_obj_str_get_data(args[2], &gender_len);
    int year_of_birth = mp_obj_get_int(args[3]);
    int n = nexusai_omop_fhir_patient_to_person_json(
        person_id,
        (const unsigned char *)fhir_id, (unsigned int)id_len,
        (const unsigned char *)gender,  (unsigned int)gender_len,
        year_of_birth,
        nx_native_buf.omop_person, (unsigned int)sizeof(nx_native_buf.omop_person));
    if (n == -1) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_patient_to_person_json: invalid input"));
    }
    if (n == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_patient_to_person_json: output overflow"));
    }
    if (n < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_patient_to_person_json: failed"));
    }
    return mp_obj_new_str((const char *)nx_native_buf.omop_person, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(omop_fhir_patient_to_person_obj, 4, 4, omop_fhir_patient_to_person);

/* _omop.fhir_observation_to_measurement_json(
 *     measurement_id, person_id, code, code_system,
 *     value, unit, measurement_date) -> str
 *
 * `value` may be None (qualitative observation, no numeric value) or
 * a float.  Other args are strings.  Returns the JSON row ready to
 * append to measurement.jsonl.  `code|code_system` is preserved in
 * measurement_source_value so downstream Athena lookup can resolve
 * the canonical measurement_concept_id.
 */
static mp_obj_t omop_fhir_observation_to_measurement(size_t n_args, const mp_obj_t *args) {
    long long measurement_id = mp_obj_get_int(args[0]);
    long long person_id      = mp_obj_get_int(args[1]);
    size_t code_len, sys_len, unit_len, date_len;
    const char *code      = mp_obj_str_get_data(args[2], &code_len);
    const char *code_sys  = mp_obj_str_get_data(args[3], &sys_len);
    /* args[4] = value (None or float) */
    unsigned int value_present = 0;
    unsigned long long value_bits = 0;
    if (args[4] != mp_const_none) {
        mp_float_t f = mp_obj_get_float(args[4]);
        double d = (double)f;
        value_present = 1;
        /* bit-cast double → u64 for the FFI */
        union { double d; unsigned long long u; } cvt;
        cvt.d = d;
        value_bits = cvt.u;
    }
    const char *unit = mp_obj_str_get_data(args[5], &unit_len);
    const char *date = mp_obj_str_get_data(args[6], &date_len);
    int n = nexusai_omop_fhir_observation_to_measurement_json(
        measurement_id, person_id,
        (const unsigned char *)code,     (unsigned int)code_len,
        (const unsigned char *)code_sys, (unsigned int)sys_len,
        value_present, value_bits,
        (const unsigned char *)unit,     (unsigned int)unit_len,
        (const unsigned char *)date,     (unsigned int)date_len,
        nx_native_buf.omop_measurement, (unsigned int)sizeof(nx_native_buf.omop_measurement));
    if (n == -1) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_observation_to_measurement_json: invalid input"));
    }
    if (n == -2) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_observation_to_measurement_json: output overflow"));
    }
    if (n < 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_omop.fhir_observation_to_measurement_json: failed"));
    }
    return mp_obj_new_str((const char *)nx_native_buf.omop_measurement, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(omop_fhir_observation_to_measurement_obj, 7, 7, omop_fhir_observation_to_measurement);

static const mp_rom_map_elem_t omop_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),                          MP_ROM_QSTR(MP_QSTR__omop)                         },
    { MP_ROM_QSTR(MP_QSTR_gender_concept_id),                 MP_ROM_PTR(&omop_gender_concept_id_obj)            },
    { MP_ROM_QSTR(MP_QSTR_loinc_concept_id),                  MP_ROM_PTR(&omop_loinc_concept_id_obj)             },
    { MP_ROM_QSTR(MP_QSTR_unit_concept_id),                   MP_ROM_PTR(&omop_unit_concept_id_obj)              },
    { MP_ROM_QSTR(MP_QSTR_icd10cm_concept_id),                MP_ROM_PTR(&omop_icd10cm_concept_id_obj)           },
    { MP_ROM_QSTR(MP_QSTR_snomed_condition_concept_id),       MP_ROM_PTR(&omop_snomed_condition_concept_id_obj)  },
    { MP_ROM_QSTR(MP_QSTR_fhir_patient_to_person_json),       MP_ROM_PTR(&omop_fhir_patient_to_person_obj)       },
    { MP_ROM_QSTR(MP_QSTR_fhir_observation_to_measurement_json), MP_ROM_PTR(&omop_fhir_observation_to_measurement_obj) },
    { MP_ROM_QSTR(MP_QSTR_fhir_condition_to_condition_occurrence_json), MP_ROM_PTR(&omop_fhir_condition_to_condition_occurrence_obj) },
    { MP_ROM_QSTR(MP_QSTR_rxnorm_concept_id),                 MP_ROM_PTR(&omop_rxnorm_concept_id_obj)            },
    { MP_ROM_QSTR(MP_QSTR_fhir_medication_to_drug_exposure_json), MP_ROM_PTR(&omop_fhir_medication_to_drug_exposure_obj) },
    { MP_ROM_QSTR(MP_QSTR_ddl_all_postgres),                  MP_ROM_PTR(&omop_ddl_all_postgres_obj)             },
    { MP_ROM_QSTR(MP_QSTR_ddl_foreign_keys_postgres),         MP_ROM_PTR(&omop_ddl_foreign_keys_postgres_obj)    },
};
MP_DEFINE_CONST_DICT(omop_module_globals, omop_module_globals_table);

const mp_obj_module_t mp_module__omop = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&omop_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__omop, mp_module__omop);

// ─────────────────────────────────────────────────────────────────────────────
// _time — NTP-backed wall-clock for MicroPython
// ─────────────────────────────────────────────────────────────────────────────

extern unsigned int nexusai_ntp_current_secs(void);

// _time.time() → int (Unix seconds, 0 if unsynced)
static mp_obj_t mp_time_time(void) {
    return MP_OBJ_NEW_SMALL_INT((mp_int_t)nexusai_ntp_current_secs());
}
MP_DEFINE_CONST_FUN_OBJ_0(mp_time_time_obj, mp_time_time);

// _time.localtime([secs]) → tuple (year,month,mday,hour,min,sec,wday,yday)
// Simplified UTC breakdown — no timezone support.
static mp_obj_t mp_time_localtime(size_t n_args, const mp_obj_t *args) {
    unsigned int s = (n_args > 0) ? (unsigned int)mp_obj_get_int(args[0])
                                  : nexusai_ntp_current_secs();
    // days since epoch
    unsigned int days = s / 86400;
    unsigned int rem  = s % 86400;
    unsigned int hour = rem / 3600;
    unsigned int min  = (rem % 3600) / 60;
    unsigned int sec  = rem % 60;

    // Gregorian year/month/day
    unsigned int year = 1970;
    while (1) {
        unsigned int dy = ((year % 4 == 0 && year % 100 != 0) || year % 400 == 0) ? 366 : 365;
        if (days < dy) break;
        days -= dy;
        year++;
    }
    static const unsigned int mdays[12] = {31,28,31,30,31,30,31,31,30,31,30,31};
    unsigned int month = 1;
    for (int m = 0; m < 12; m++) {
        unsigned int md = mdays[m];
        if (m == 1 && ((year % 4 == 0 && year % 100 != 0) || year % 400 == 0)) md = 29;
        if (days < md) break;
        days -= md;
        month++;
    }
    unsigned int mday = days + 1;
    // wday: 0=Mon … 6=Sun (rough: epoch Jan 1 1970 was Thursday=3)
    unsigned int total_days = s / 86400;
    unsigned int wday = (total_days + 3) % 7;
    // yday: approximate
    unsigned int yday = mday; // simplified

    mp_obj_t t[8] = {
        MP_OBJ_NEW_SMALL_INT(year),
        MP_OBJ_NEW_SMALL_INT(month),
        MP_OBJ_NEW_SMALL_INT(mday),
        MP_OBJ_NEW_SMALL_INT(hour),
        MP_OBJ_NEW_SMALL_INT(min),
        MP_OBJ_NEW_SMALL_INT(sec),
        MP_OBJ_NEW_SMALL_INT(wday),
        MP_OBJ_NEW_SMALL_INT(yday),
    };
    return mp_obj_new_tuple(8, t);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(mp_time_localtime_obj, 0, 1, mp_time_localtime);

// UCF TIME-001: real monotonic ticks + wall-clock quality from the kernel.
extern unsigned int nexusai_time_ticks_ms(void);
extern unsigned int nexusai_time_quality(void);

// _time.ticks_ms() → int (monotonic ms since boot, wraps at 2^30)
static mp_obj_t mp_time_ticks_ms(void) {
    return MP_OBJ_NEW_SMALL_INT((mp_int_t)nexusai_time_ticks_ms());
}
MP_DEFINE_CONST_FUN_OBJ_0(mp_time_ticks_ms_obj, mp_time_ticks_ms);

// _time.quality() → int (0 unset, 1 rtc, 2 ntp, 3 manual)
static mp_obj_t mp_time_quality(void) {
    return MP_OBJ_NEW_SMALL_INT((mp_int_t)nexusai_time_quality());
}
MP_DEFINE_CONST_FUN_OBJ_0(mp_time_quality_obj, mp_time_quality);

// _time.sleep_ms(ms) (2026-12-02): `time.sleep` was missing on the device.
// Waits on the kernel monotonic clock while running the same VM hook the
// interpreter calls between bytecodes - so the watchdog is fed, background
// services keep pumping and Ctrl-C (or a budget stop) arrives - and
// mp_handle_pending raises the KeyboardInterrupt here.  Negative = 0.
void nexusai_vm_hook_c(void);
static mp_obj_t mp_time_sleep_ms(mp_obj_t ms_obj) {
    mp_int_t ms = mp_obj_get_int(ms_obj);
    if (ms <= 0) {
        mp_handle_pending(true);
        return mp_const_none;
    }
    unsigned long long start = (unsigned long long)nexusai_time_ticks_ms();
    for (;;) {
        unsigned long long now = (unsigned long long)nexusai_time_ticks_ms();
        /* ticks_ms wraps at 2^30 (see time.py); unsigned diff mod 2^30. */
        unsigned long long elapsed = (now - start) & ((1ULL << 30) - 1);
        if (elapsed >= (unsigned long long)ms) {
            break;
        }
        nexusai_vm_hook_c();
        mp_handle_pending(true);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(mp_time_sleep_ms_obj, mp_time_sleep_ms);

static const mp_rom_map_elem_t time_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),  MP_ROM_QSTR(MP_QSTR__time)            },
    { MP_ROM_QSTR(MP_QSTR_time),      MP_ROM_PTR(&mp_time_time_obj)         },
    { MP_ROM_QSTR(MP_QSTR_localtime), MP_ROM_PTR(&mp_time_localtime_obj)    },
    { MP_ROM_QSTR(MP_QSTR_ticks_ms), MP_ROM_PTR(&mp_time_ticks_ms_obj) },
    { MP_ROM_QSTR(MP_QSTR_quality), MP_ROM_PTR(&mp_time_quality_obj) },
    { MP_ROM_QSTR(MP_QSTR_sleep_ms), MP_ROM_PTR(&mp_time_sleep_ms_obj) },
};
MP_DEFINE_CONST_DICT(time_module_globals, time_module_globals_table);

const mp_obj_module_t mp_module__time = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&time_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__time, mp_module__time);

// ─────────────────────────────────────────────────────────────────────────────
// _wlan — WiFi driver interface for RK3588 (Orange Pi 5)
// ─────────────────────────────────────────────────────────────────────────────

extern int  nexusai_wlan_init(void);
extern int  nexusai_wlan_set_mode(unsigned int mode);  // 0=Off, 1=STA, 2=AP, 3=STA+AP
extern int  nexusai_wlan_scan(unsigned char *buf, unsigned int max_len, unsigned int *count);
extern int  nexusai_wlan_connect(const char *ssid, const char *password);
extern int  nexusai_wlan_disconnect(void);
extern int  nexusai_wlan_status(unsigned int *mode, unsigned int *connected);
extern int  nexusai_wlan_is_connected(void);
extern int  nexusai_wlan_network_config(unsigned char *ip, unsigned char *gateway,
                                        unsigned char *netmask, unsigned char *dns);
extern int  nexusai_wlan_mac_address(unsigned char *mac);
extern int  nexusai_wlan_chipset(unsigned char *name, unsigned int max_len);
extern void nexusai_wlan_print_status(void);

/* _wlan.init() → True, or raises OSError */
static mp_obj_t wlan_init(void) {
    int rc = nexusai_wlan_init();
    if (rc != 0) {
        mp_raise_OSError(MP_EIO);
    }
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_0(wlan_init_obj, wlan_init);

/* _wlan.set_mode(mode) → None; mode: 0=Off, 1=STA, 2=AP, 3=STA+AP */
static mp_obj_t wlan_set_mode(mp_obj_t mode_obj) {
    unsigned int mode = (unsigned int)mp_obj_get_int(mode_obj);
    int rc = nexusai_wlan_set_mode(mode);
    if (rc != 0) {
        mp_raise_OSError(MP_EIO);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(wlan_set_mode_obj, wlan_set_mode);

/* _wlan.scan() → list of (ssid, bssid, channel, rssi, security) tuples */
static mp_obj_t wlan_scan(void) {
    unsigned char buf[2048];  // Large enough for ~20 APs
    unsigned int count = 0;
    int rc = nexusai_wlan_scan(buf, sizeof(buf), &count);
    if (rc != 0) {
        mp_raise_OSError(MP_EIO);
    }

    mp_obj_t result_list = mp_obj_new_list(0, NULL);
    unsigned char *ptr = buf;

    for (unsigned int i = 0; i < count; i++) {
        // Parse format: ssid_len(1) + ssid(var) + bssid(6) + channel(1) + rssi(1) + security(1)
        unsigned char ssid_len = *ptr++;
        if (ptr + ssid_len + 9 > buf + sizeof(buf)) break;

        mp_obj_t ssid = mp_obj_new_str((const char *)ptr, ssid_len);
        ptr += ssid_len;

        mp_obj_t bssid = mp_obj_new_bytes(ptr, 6);
        ptr += 6;

        mp_obj_t channel = mp_obj_new_int(*ptr++);
        mp_obj_t rssi = mp_obj_new_int((int8_t)*ptr++);
        mp_obj_t security = mp_obj_new_int(*ptr++);

        mp_obj_t tuple = mp_obj_new_tuple(5, NULL);
        ((mp_obj_tuple_t *)MP_OBJ_TO_PTR(tuple))->items[0] = ssid;
        ((mp_obj_tuple_t *)MP_OBJ_TO_PTR(tuple))->items[1] = bssid;
        ((mp_obj_tuple_t *)MP_OBJ_TO_PTR(tuple))->items[2] = channel;
        ((mp_obj_tuple_t *)MP_OBJ_TO_PTR(tuple))->items[3] = rssi;
        ((mp_obj_tuple_t *)MP_OBJ_TO_PTR(tuple))->items[4] = security;

        mp_obj_list_append(result_list, tuple);
    }

    return result_list;
}
MP_DEFINE_CONST_FUN_OBJ_0(wlan_scan_obj, wlan_scan);

/* _wlan.connect(ssid, password) → None */
static mp_obj_t wlan_connect(mp_obj_t ssid_obj, mp_obj_t pw_obj) {
    const char *ssid = mp_obj_str_get_str(ssid_obj);
    const char *password = mp_obj_str_get_str(pw_obj);
    int rc = nexusai_wlan_connect(ssid, password);
    if (rc != 0) {
        mp_raise_OSError(MP_ETIMEDOUT);  // Connection failed
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(wlan_connect_obj, wlan_connect);

/* _wlan.connect_save(ssid, password) → None: joined AND kept over restarts
 * once _wlan.wait saw it joined (2026-12-30). */
extern int nexusai_wlan_connect_save(const char *ssid, const char *password);
static mp_obj_t wlan_connect_save(mp_obj_t ssid_obj, mp_obj_t pw_obj) {
    const char *ssid = mp_obj_str_get_str(ssid_obj);
    const char *password = mp_obj_str_get_str(pw_obj);
    if (nexusai_wlan_connect_save(ssid, password) != 0) {
        mp_raise_OSError(MP_ETIMEDOUT);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(wlan_connect_save_obj, wlan_connect_save);

/* _wlan.forget() → True when a saved network was removed */
extern int nexusai_wlan_forget(void);
static mp_obj_t wlan_forget(void) {
    int rc = nexusai_wlan_forget();
    if (rc < 0) {
        mp_raise_OSError(MP_EACCES);
    }
    return mp_obj_new_bool(rc == 1);
}
MP_DEFINE_CONST_FUN_OBJ_0(wlan_forget_obj, wlan_forget);

/* _wlan.disconnect() → None */
static mp_obj_t wlan_disconnect(void) {
    nexusai_wlan_disconnect();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(wlan_disconnect_obj, wlan_disconnect);

/* _wlan.status() → {'mode': int, 'connected': bool} */
static mp_obj_t wlan_status(void) {
    unsigned int mode = 0, connected = 0;
    nexusai_wlan_status(&mode, &connected);

    mp_obj_t d = mp_obj_new_dict(2);
    mp_obj_dict_store(d, MP_OBJ_NEW_QSTR(MP_QSTR_mode), mp_obj_new_int(mode));
    mp_obj_dict_store(d, MP_OBJ_NEW_QSTR(MP_QSTR_connected), mp_obj_new_bool(connected));
    return d;
}
MP_DEFINE_CONST_FUN_OBJ_0(wlan_status_obj, wlan_status);

/* _wlan.is_connected() → bool */
static mp_obj_t wlan_is_connected(void) {
    int rc = nexusai_wlan_is_connected();
    return mp_obj_new_bool(rc != 0);
}
MP_DEFINE_CONST_FUN_OBJ_0(wlan_is_connected_obj, wlan_is_connected);

/* _wlan.network_config() → (ip, gateway, netmask, dns) as 4-tuples of bytes */
static mp_obj_t wlan_network_config(void) {
    unsigned char ip[4], gateway[4], netmask[4], dns[4];
    int rc = nexusai_wlan_network_config(ip, gateway, netmask, dns);
    if (rc != 0) {
        mp_raise_OSError(MP_EIO);
    }

    mp_obj_t tuple = mp_obj_new_tuple(4, NULL);
    ((mp_obj_tuple_t *)MP_OBJ_TO_PTR(tuple))->items[0] = mp_obj_new_bytes(ip, 4);
    ((mp_obj_tuple_t *)MP_OBJ_TO_PTR(tuple))->items[1] = mp_obj_new_bytes(gateway, 4);
    ((mp_obj_tuple_t *)MP_OBJ_TO_PTR(tuple))->items[2] = mp_obj_new_bytes(netmask, 4);
    ((mp_obj_tuple_t *)MP_OBJ_TO_PTR(tuple))->items[3] = mp_obj_new_bytes(dns, 4);
    return tuple;
}
MP_DEFINE_CONST_FUN_OBJ_0(wlan_network_config_obj, wlan_network_config);

/* _wlan.mac_address() → bytes (6 bytes) */
static mp_obj_t wlan_mac_address(void) {
    unsigned char mac[6];
    int rc = nexusai_wlan_mac_address(mac);
    if (rc != 0) {
        mp_raise_OSError(MP_EIO);
    }
    return mp_obj_new_bytes(mac, 6);
}
MP_DEFINE_CONST_FUN_OBJ_0(wlan_mac_address_obj, wlan_mac_address);

/* _wlan.chipset() → str (chipset name) */
static mp_obj_t wlan_chipset(void) {
    unsigned char name[64];
    int rc = nexusai_wlan_chipset(name, sizeof(name));
    if (rc != 0) {
        return mp_obj_new_str("Unknown", 7);
    }
    return mp_obj_new_str((const char *)name, strlen((const char *)name));
}
MP_DEFINE_CONST_FUN_OBJ_0(wlan_chipset_obj, wlan_chipset);

/* _wlan.print_status() → None (prints to UART) */
static mp_obj_t wlan_print_status_fn(void) {
    nexusai_wlan_print_status();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(wlan_print_status_obj, wlan_print_status_fn);

/* _wlan.info() -> (phase, online, channel, rssi, bssid, ssid, security), or
 * None without the Orange Pi 5 Plus station (2026-12-20). */
extern int nexusai_wlan_info(unsigned char *buf, unsigned int max_len);
static mp_obj_t wlan_info(void) {
    unsigned char b[320];
    int n = nexusai_wlan_info(b, sizeof(b));
    if (n < 12) {
        return mp_const_none;
    }
    unsigned int sl = b[10];
    unsigned int cl = b[11 + sl];
    if (12 + sl + cl > (unsigned int)n) {
        return mp_const_none;
    }
    mp_obj_t items[7] = {
        mp_obj_new_int(b[0]),
        mp_obj_new_bool(b[1]),
        mp_obj_new_int(b[2]),
        mp_obj_new_int((int8_t)b[3]),
        mp_obj_new_bytes(b + 4, 6),
        mp_obj_new_bytes(b + 11, sl),
        mp_obj_new_str((const char *)b + 12 + sl, cl),
    };
    return mp_obj_new_tuple(7, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(wlan_info_obj, wlan_info);

/* _wlan.wait(timeout_ms, had_password) -> (code, message); code 0 online,
 * 1 joined without an address, 2 failed, 3 timed out, -1 no such station.
 * The kernel runs the network and the DHCP client while it waits. */
extern int nexusai_wlan_wait(unsigned int timeout_ms, unsigned int had_password,
                             unsigned char *msg, unsigned int max_len);
static mp_obj_t wlan_wait(mp_obj_t timeout_obj, mp_obj_t had_pw_obj) {
    unsigned char msg[256];
    msg[0] = 0;
    mp_int_t t = mp_obj_get_int(timeout_obj);
    if (t < 0) {
        t = 0;
    }
    int rc = nexusai_wlan_wait((unsigned int)t, mp_obj_is_true(had_pw_obj) ? 1 : 0,
                               msg, sizeof(msg));
    mp_obj_t items[2] = {
        mp_obj_new_int(rc),
        mp_obj_new_str((const char *)msg, strlen((const char *)msg)),
    };
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_2(wlan_wait_obj, wlan_wait);

static const mp_rom_map_elem_t wlan_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),       MP_ROM_QSTR(MP_QSTR__wlan)          },
    { MP_ROM_QSTR(MP_QSTR_init),           MP_ROM_PTR(&wlan_init_obj)          },
    { MP_ROM_QSTR(MP_QSTR_set_mode),       MP_ROM_PTR(&wlan_set_mode_obj)      },
    { MP_ROM_QSTR(MP_QSTR_scan),           MP_ROM_PTR(&wlan_scan_obj)          },
    { MP_ROM_QSTR(MP_QSTR_connect),        MP_ROM_PTR(&wlan_connect_obj)       },
    { MP_ROM_QSTR(MP_QSTR_connect_save),   MP_ROM_PTR(&wlan_connect_save_obj)  },
    { MP_ROM_QSTR(MP_QSTR_forget),         MP_ROM_PTR(&wlan_forget_obj)        },
    { MP_ROM_QSTR(MP_QSTR_disconnect),     MP_ROM_PTR(&wlan_disconnect_obj)    },
    { MP_ROM_QSTR(MP_QSTR_status),         MP_ROM_PTR(&wlan_status_obj)        },
    { MP_ROM_QSTR(MP_QSTR_is_connected),   MP_ROM_PTR(&wlan_is_connected_obj)  },
    { MP_ROM_QSTR(MP_QSTR_network_config), MP_ROM_PTR(&wlan_network_config_obj)},
    { MP_ROM_QSTR(MP_QSTR_mac_address),    MP_ROM_PTR(&wlan_mac_address_obj)   },
    { MP_ROM_QSTR(MP_QSTR_chipset),        MP_ROM_PTR(&wlan_chipset_obj)       },
    { MP_ROM_QSTR(MP_QSTR_print_status),   MP_ROM_PTR(&wlan_print_status_obj)  },
    { MP_ROM_QSTR(MP_QSTR_info),           MP_ROM_PTR(&wlan_info_obj)          },
    { MP_ROM_QSTR(MP_QSTR_wait),           MP_ROM_PTR(&wlan_wait_obj)          },
};
MP_DEFINE_CONST_DICT(wlan_module_globals, wlan_module_globals_table);

const mp_obj_module_t mp_module_wlan = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&wlan_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__wlan, mp_module_wlan);

/* ─── Firewall config FFI (Mode P) ─────────────────────────────────────── */
extern int nexusai_fw_is_enabled(void);
extern int nexusai_fw_default_policy(void);
extern int nexusai_fw_rule_count(void);
extern int nexusai_fw_add_rule(const unsigned char *action, size_t action_len,
                               const unsigned char *proto, size_t proto_len,
                               const unsigned char *src, size_t src_len,
                               const unsigned char *dst, size_t dst_len,
                               const unsigned char *port, size_t port_len,
                               const unsigned char *comment, size_t comment_len);
extern int nexusai_fw_remove_rule(unsigned int id);
extern int nexusai_fw_enable_rule(unsigned int id, unsigned int on);
extern int nexusai_fw_set_enabled(unsigned int on);
extern int nexusai_fw_set_default_drop(unsigned int drop);
extern int nexusai_fw_flush(void);

// ─── Native '_gui' module ────────────────────────────────────────────────────
//
// Low-level display and input primitives callable from Python.
// Higher-level widgets are built in gui.py on top of this native module.

extern int  nexusai_gui_screen_info(unsigned int *out_w, unsigned int *out_h);
extern void nexusai_gui_begin_frame(void);
extern void nexusai_gui_end_frame(void);
extern void nexusai_gui_set_background_active(int active, int apps_left);
extern void nexusai_gui_scene_snapshot(void);
extern int  nexusai_gui_scene_cache_valid(void);
extern int  nexusai_gui_scene_restore_rect(unsigned int x, unsigned int y, unsigned int w, unsigned int h);
extern int  nexusai_gui_scene_update_rect(unsigned int x, unsigned int y, unsigned int w, unsigned int h);
extern void nexusai_gui_hittest_begin(void);
extern void nexusai_gui_hittest_add(unsigned int id, int x, int y, int w, int h, int z);
extern int  nexusai_gui_hittest_query(int mx, int my);
extern void nexusai_gui_widget_cache_capture(unsigned int id, unsigned int x, unsigned int y, unsigned int w, unsigned int h);
extern int  nexusai_gui_widget_cache_blit(unsigned int id, unsigned int x, unsigned int y, unsigned int w, unsigned int h);
extern int  nexusai_gui_widget_cache_hover(unsigned int id, int sx, int sy, int sw, int sh, unsigned int tint);
extern int  nexusai_gui_widget_cache_update_rect(unsigned int id, unsigned int wx, unsigned int wy, unsigned int ww, unsigned int wh, unsigned int dx, unsigned int dy, unsigned int dw, unsigned int dh);
extern void nexusai_gui_idle_wait(unsigned int budget_ms, unsigned int seen_x, unsigned int seen_y, unsigned int seen_btns);
extern void nexusai_gui_frame_rect(unsigned int x, unsigned int y, unsigned int w, unsigned int h);
extern void nexusai_gui_widget_cache_clear(void);
extern void nexusai_gui_theme_set(unsigned int idx, unsigned int color);
extern void nexusai_gui_draw_metric_card(unsigned int x, unsigned int y, unsigned int w, unsigned int h,
    unsigned int scale, unsigned int desktop, unsigned int active, unsigned int progress, unsigned int accent,
    const unsigned char *title, unsigned int title_len,
    const unsigned char *value, unsigned int value_len,
    const unsigned char *sub, unsigned int sub_len);
extern void nexusai_gui_rows_card_frame(unsigned int x, unsigned int y, unsigned int w, unsigned int h,
    unsigned int scale, unsigned int desktop, unsigned int accent,
    const unsigned char *title, unsigned int title_len,
    const unsigned char *badge, unsigned int badge_len,
    const unsigned char *footer, unsigned int footer_len);
extern void nexusai_gui_rows_card_row(unsigned int x, unsigned int y, unsigned int w,
    unsigned int scale, unsigned int accent, unsigned int active_row, unsigned int i, unsigned int n,
    unsigned int color,
    const unsigned char *label, unsigned int label_len,
    const unsigned char *status, unsigned int status_len);
extern void nexusai_gui_log_card_frame(unsigned int x, unsigned int y, unsigned int w, unsigned int h,
    unsigned int scale, unsigned int desktop, unsigned int accent,
    const unsigned char *title, unsigned int title_len,
    const unsigned char *badge, unsigned int badge_len);
extern void nexusai_gui_log_card_line(unsigned int x, unsigned int y, unsigned int w,
    unsigned int scale, unsigned int accent, unsigned int active_row, unsigned int i, unsigned int n,
    unsigned int color, const unsigned char *text, unsigned int text_len);
extern void nexusai_gui_draw_button2(unsigned int x, unsigned int y, unsigned int w, unsigned int h,
    unsigned int uiscale, unsigned int textscale, unsigned int flags, unsigned int base_bg, unsigned int base_fg,
    const unsigned char *label, unsigned int label_len);
extern void nexusai_gui_draw_progress(unsigned int x, unsigned int y, unsigned int w, unsigned int h,
    unsigned int uiscale, unsigned int flags, unsigned int value, unsigned int base_bg, unsigned int base_fg);
extern void nexusai_gui_draw_check(unsigned int x, unsigned int y, unsigned int h, unsigned int box_sz,
    unsigned int uiscale, unsigned int textscale, unsigned int flags,
    const unsigned char *label, unsigned int label_len);
extern void nexusai_gui_fill_rect(unsigned int x, unsigned int y,
                                 unsigned int w, unsigned int h,
                                 unsigned int argb);
extern void nexusai_gui_clear(unsigned int argb);
extern unsigned int nexusai_gui_draw_text(unsigned int x, unsigned int y,
                                         const unsigned char *text,
                                         unsigned int text_len,
                                         unsigned int fg, unsigned int bg,
                                         unsigned int scale);
extern unsigned int nexusai_gui_text_width(const unsigned char *text,
                                          unsigned int text_len,
                                          unsigned int scale);
/* Font library (2026-11-28): explicit-family twins + family listing. */
extern unsigned int nexusai_gui_draw_text_font(unsigned int x, unsigned int y,
                                              const unsigned char *text,
                                              unsigned int text_len,
                                              unsigned int fg, unsigned int bg,
                                              unsigned int scale,
                                              const unsigned char *font,
                                              unsigned int font_len,
                                              unsigned int bold);
extern unsigned int nexusai_gui_text_width_font(const unsigned char *text,
                                               unsigned int text_len,
                                               unsigned int scale,
                                               const unsigned char *font,
                                               unsigned int font_len,
                                               unsigned int bold);
extern unsigned int nexusai_gui_font_name(unsigned int index,
                                         unsigned char *out, unsigned int cap);
extern void nexusai_gui_draw_button(unsigned int x, unsigned int y,
                                   unsigned int w, unsigned int h,
                                   const unsigned char *label,
                                   unsigned int label_len,
                                   unsigned int pressed);
extern int  nexusai_gui_message_box(const unsigned char *title, unsigned int title_len,
                                   const unsigned char *msg, unsigned int msg_len,
                                   unsigned int screen_w, unsigned int screen_h);
extern int  nexusai_gui_mouse_state(unsigned int *out_x, unsigned int *out_y,
                                   unsigned int *out_buttons);
extern void nexusai_gui_draw_raised(unsigned int x, unsigned int y,
                                   unsigned int w, unsigned int h);
extern void nexusai_gui_draw_sunken(unsigned int x, unsigned int y,
                                   unsigned int w, unsigned int h);
extern int  nexusai_gui_draw_rgb(unsigned int x, unsigned int y,
                                unsigned int w, unsigned int h,
                                const unsigned char *data, unsigned int data_len);
extern void nexusai_gui_fill_rounded_rect(unsigned int x, unsigned int y,
                                         unsigned int w, unsigned int h,
                                         unsigned int radius, unsigned int argb);
extern void nexusai_gui_fill_gradient_v(unsigned int x, unsigned int y,
                                       unsigned int w, unsigned int h,
                                       unsigned int top_argb, unsigned int bot_argb);
extern void nexusai_gui_draw_shadow(unsigned int x, unsigned int y,
                                   unsigned int w, unsigned int h,
                                   unsigned int offset, unsigned int layers);
extern void nexusai_gui_draw_hline(unsigned int x, unsigned int y,
                                  unsigned int len, unsigned int argb);
extern void nexusai_gui_draw_vline(unsigned int x, unsigned int y,
                                  unsigned int len, unsigned int argb);
extern int  nexusai_gui_pop_key(unsigned int *out_code,
                               unsigned int *out_pressed);
extern int  nexusai_gui_is_key_down(unsigned int code);
extern int  nexusai_gui_key_char(unsigned int code, unsigned int pressed);
extern int  nexusai_gui_set_active_display(unsigned int id);
extern unsigned int nexusai_gui_screen_count(void);
extern void nexusai_gui_set_theme(unsigned int idx);
extern unsigned int nexusai_gui_cycle_theme(void);
extern unsigned int nexusai_gui_theme_count(void);
extern void nexusai_gui_set_custom_theme_color(unsigned int field, unsigned int color);
extern unsigned int nexusai_gui_get_theme_color(unsigned int field);
extern void nexusai_gui_init_custom_theme(unsigned int base_idx);
extern void nexusai_gui_apply_custom_theme(void);
extern void nexusai_gui_deactivate_custom_theme(void);
extern int  nexusai_gui_add_icon(unsigned int x, unsigned int y,
                                const unsigned char *label, unsigned int label_len,
                                unsigned int kind);
extern int  nexusai_gui_remove_icon(unsigned int idx);
extern unsigned int nexusai_gui_icon_count(void);
extern int  nexusai_gui_add_window(unsigned int x, unsigned int y,
                                  unsigned int w, unsigned int h,
                                  const unsigned char *title, unsigned int title_len);
extern int  nexusai_gui_close_window(unsigned int idx);
extern int  nexusai_gui_move_window(unsigned int idx, unsigned int x, unsigned int y);
extern int  nexusai_gui_resize_window(unsigned int idx, unsigned int w, unsigned int h);
extern int  nexusai_gui_set_window_title(unsigned int idx,
                                        const unsigned char *title, unsigned int title_len);
extern unsigned int nexusai_gui_window_count(void);
extern void nexusai_gui_get_window_geom(unsigned int idx,
                                       unsigned int *out_x, unsigned int *out_y,
                                       unsigned int *out_w, unsigned int *out_h);
extern void nexusai_gui_mark_dirty(void);
extern void nexusai_gui_get_screen_size(unsigned int *out_w, unsigned int *out_h);
extern int  nexusai_gui_focus_window(unsigned int idx);
extern unsigned int nexusai_gui_active_window(void);
/* Responsive layout & frame helpers */
extern unsigned int nexusai_gui_responsive_width(void);
extern unsigned int nexusai_gui_responsive_height(void);
extern unsigned int nexusai_gui_content_padding(void);
extern void nexusai_gui_grid_layout(unsigned int *out_cols, unsigned int *out_gap, unsigned int *out_pad);
extern void nexusai_gui_advance_frame(void);
extern int  nexusai_gui_is_input_responsive(void);
extern void nexusai_gui_record_user_action(void);
extern void nexusai_gui_set_do_not_interrupt(int on);
extern int nexusai_gui_persistence_state(void);
extern void nexusai_gui_mark_live_video(void);
extern unsigned long long nexusai_gui_monotonic_us(void);
extern int  nexusai_gui_hwbar(unsigned int x, unsigned int y, unsigned int w, unsigned int h, unsigned int pct, unsigned int track, unsigned int fill);
extern int  nexusai_gui_hwbar_off(void);
extern int  nexusai_gui_hwbar_setup(unsigned int x, unsigned int y, unsigned int w, unsigned int h);
extern int  nexusai_gui_hwbar_paint(unsigned int pct, unsigned int track, unsigned int fill);
extern void nexusai_gui_cursor_overlay_move(unsigned int x, unsigned int y, unsigned int scale);
extern void nexusai_gui_cursor_overlay_reset(void);
extern void nexusai_gui_cursor_overlay_clear(void);
/* Animation: kind 0=FadeIn 1=FadeOut 2=SlideInLeft 3=SlideInRight 4=SlideInDown */
extern void         nexusai_gui_anim_start(unsigned int win_idx, unsigned int kind, unsigned int speed);
extern unsigned int nexusai_gui_anim_tick(void);
extern void         nexusai_gui_anim_offsets(unsigned int win_idx, int *out_tx, int *out_ty, int *out_alpha);
/* Scroll */
extern void nexusai_gui_scroll_set_max(unsigned int view, int max);
extern void nexusai_gui_scroll_push(unsigned int view, int delta);
extern int  nexusai_gui_scroll_tick(void);
extern int  nexusai_gui_scroll_offset(unsigned int view);
/* Touch / Gesture: up returns 0=None 1=Tap 2=Hold 3=SwipeLeft 4=SwipeRight 5=SwipeUp 6=SwipeDown */
extern void         nexusai_gui_touch_down(int x, int y);
extern void         nexusai_gui_touch_move(int x, int y);
extern unsigned int nexusai_gui_touch_up(void);
extern int          nexusai_gui_is_holding(void);
extern void         nexusai_gui_drag_delta(int *out_dx, int *out_dy);

// ─── Medical Image Processing FFI ──────────────────────────────────────────
extern int  nexusai_medimg_create(unsigned int width, unsigned int height);
extern int  nexusai_medimg_grayscale(int image_handle, unsigned int user_id);
extern int  nexusai_medimg_blur(int image_handle, unsigned int user_id);
extern int  nexusai_medimg_sobel_edges(int image_handle, unsigned int user_id);
extern int  nexusai_medimg_encrypt(int image_handle, unsigned int user_id,
                                   unsigned char **out_data_ptr, unsigned int *out_len);
extern void nexusai_medimg_free_buffer(unsigned char *ptr, unsigned int len);
extern int  nexusai_medimg_decrypt(const unsigned char *encrypted_ptr, unsigned int encrypted_len,
                                   unsigned int user_id);
extern int  nexusai_medimg_hash(int image_handle, unsigned int user_id, unsigned char *out_hash_ptr);
extern int  nexusai_medimg_dims(int image_handle, unsigned int *out_width, unsigned int *out_height);
extern int  nexusai_medimg_free(int image_handle);
extern int  nexusai_medimg_dicom_parse(const unsigned char *data_ptr, unsigned int data_len, unsigned int user_id);

// ─── Secure Webhooks FFI ──────────────────────────────────────────────────────
extern int  nexusai_webhook_register(unsigned int endpoint_id, const unsigned char *url_ptr, unsigned int url_len);
extern int  nexusai_webhook_unregister(unsigned int endpoint_id);
extern unsigned int nexusai_webhook_count(void);
extern int  nexusai_webhook_send(unsigned int endpoint_id,
                                 const unsigned char *event_type_ptr, unsigned int event_type_len,
                                 const unsigned char *payload_ptr, unsigned int payload_len,
                                 unsigned int user_id);
extern int  nexusai_webhook_sign(const unsigned char *payload_ptr, unsigned int payload_len,
                                 unsigned int user_id, unsigned char *out_sig_ptr);
extern int  nexusai_webhook_encrypt(const unsigned char *payload_ptr, unsigned int payload_len,
                                    unsigned int user_id, unsigned char **out_ptr,
                                    unsigned int *out_len);
extern void nexusai_webhook_free_buffer(unsigned char *ptr, unsigned int len);
extern int  nexusai_webhook_decrypt(const unsigned char *encrypted_ptr, unsigned int encrypted_len,
                                    unsigned int user_id, unsigned char **out_ptr,
                                    unsigned int *out_len);

// ─── Secure Webhooks Module Wrappers ──────────────────────────────────────────

/* _webhook.register(endpoint_id, url) -> result */
static mp_obj_t webhook_register(mp_obj_t endpoint_obj, mp_obj_t url_obj) {
    unsigned int endpoint_id = mp_obj_get_int(endpoint_obj);

    // Handle both bytes and str
    mp_buffer_info_t url_info;
    mp_get_buffer_raise(url_obj, &url_info, MP_BUFFER_READ);

    int result = nexusai_webhook_register(endpoint_id, (const unsigned char *)url_info.buf, url_info.len);
    return mp_obj_new_int(result);
}
MP_DEFINE_CONST_FUN_OBJ_2(webhook_register_obj, webhook_register);

/* _webhook.unregister(endpoint_id) -> result */
static mp_obj_t webhook_unregister(mp_obj_t endpoint_obj) {
    unsigned int endpoint_id = mp_obj_get_int(endpoint_obj);
    int result = nexusai_webhook_unregister(endpoint_id);
    return mp_obj_new_int(result);
}
MP_DEFINE_CONST_FUN_OBJ_1(webhook_unregister_obj, webhook_unregister);

/* _webhook.count() -> endpoint_count */
static mp_obj_t webhook_count(void) {
    unsigned int count = nexusai_webhook_count();
    return mp_obj_new_int(count);
}
MP_DEFINE_CONST_FUN_OBJ_0(webhook_count_obj, webhook_count);

/* _webhook.send(endpoint_id, event_type, payload, user_id) -> result */
static mp_obj_t webhook_send(size_t n_args, const mp_obj_t *args) {
    unsigned int endpoint_id = mp_obj_get_int(args[0]);
    mp_buffer_info_t event_info, payload_info;
    mp_get_buffer_raise(args[1], &event_info, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &payload_info, MP_BUFFER_READ);
    unsigned int user_id = mp_obj_get_int(args[3]);

    int result = nexusai_webhook_send(
        endpoint_id,
        (const unsigned char *)event_info.buf, event_info.len,
        (const unsigned char *)payload_info.buf, payload_info.len,
        user_id
    );
    return mp_obj_new_int(result);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(webhook_send_obj, 4, 4, webhook_send);

/* _webhook.sign(payload, user_id) -> signature_bytes (32 bytes) */
static mp_obj_t webhook_sign(mp_obj_t payload_obj, mp_obj_t user_obj) {
    mp_buffer_info_t payload_info;
    mp_get_buffer_raise(payload_obj, &payload_info, MP_BUFFER_READ);
    unsigned int user_id = mp_obj_get_int(user_obj);

    unsigned char sig_buf[32];
    int result = nexusai_webhook_sign(
        (const unsigned char *)payload_info.buf,
        payload_info.len,
        user_id,
        sig_buf
    );

    if (result != 0) {
        return mp_const_none;
    }

    return mp_obj_new_bytes(sig_buf, 32);
}
MP_DEFINE_CONST_FUN_OBJ_2(webhook_sign_obj, webhook_sign);

/* _webhook.encrypt(payload, user_id) -> encrypted_bytes */
static mp_obj_t webhook_encrypt(mp_obj_t payload_obj, mp_obj_t user_obj) {
    mp_buffer_info_t payload_info;
    mp_get_buffer_raise(payload_obj, &payload_info, MP_BUFFER_READ);
    unsigned int user_id = mp_obj_get_int(user_obj);

    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int result = nexusai_webhook_encrypt(
        (const unsigned char *)payload_info.buf,
        payload_info.len,
        user_id,
        &out_ptr,
        &out_len
    );

    if (result != 0 || out_ptr == NULL) {
        return mp_const_none;
    }

    mp_obj_t ret = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_webhook_free_buffer(out_ptr, out_len);
    return ret;
}
MP_DEFINE_CONST_FUN_OBJ_2(webhook_encrypt_obj, webhook_encrypt);

/* _webhook.decrypt(encrypted_data, user_id) -> payload_bytes */
static mp_obj_t webhook_decrypt(mp_obj_t encrypted_obj, mp_obj_t user_obj) {
    mp_buffer_info_t encrypted_info;
    mp_get_buffer_raise(encrypted_obj, &encrypted_info, MP_BUFFER_READ);
    unsigned int user_id = mp_obj_get_int(user_obj);

    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int result = nexusai_webhook_decrypt(
        (const unsigned char *)encrypted_info.buf,
        encrypted_info.len,
        user_id,
        &out_ptr,
        &out_len
    );

    if (result != 0 || out_ptr == NULL) {
        return mp_const_none;
    }

    mp_obj_t ret = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_webhook_free_buffer(out_ptr, out_len);
    return ret;
}
MP_DEFINE_CONST_FUN_OBJ_2(webhook_decrypt_obj, webhook_decrypt);

// ─── Webhook Module Registration ──────────────────────────────────────────────

static const mp_rom_map_elem_t webhook_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),   MP_ROM_QSTR(MP_QSTR__webhook)      },
    { MP_ROM_QSTR(MP_QSTR_register),   MP_ROM_PTR(&webhook_register_obj)  },
    { MP_ROM_QSTR(MP_QSTR_unregister), MP_ROM_PTR(&webhook_unregister_obj) },
    { MP_ROM_QSTR(MP_QSTR_count),      MP_ROM_PTR(&webhook_count_obj)     },
    { MP_ROM_QSTR(MP_QSTR_send),       MP_ROM_PTR(&webhook_send_obj)      },
    { MP_ROM_QSTR(MP_QSTR_sign),       MP_ROM_PTR(&webhook_sign_obj)      },
    { MP_ROM_QSTR(MP_QSTR_encrypt),    MP_ROM_PTR(&webhook_encrypt_obj)   },
    { MP_ROM_QSTR(MP_QSTR_decrypt),    MP_ROM_PTR(&webhook_decrypt_obj)   },
};
MP_DEFINE_CONST_DICT(webhook_module_globals, webhook_module_globals_table);

const mp_obj_module_t mp_module_webhook = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&webhook_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__webhook, mp_module_webhook);

// ─── Audit Log Module (_audit) ───────────────────────────────────────────────
extern unsigned int nexusai_audit_count(void);
extern int          nexusai_audit_export(unsigned char *out_ptr,
                                        unsigned int max_entries,
                                        unsigned int *out_entries_written);
extern int nexusai_audit_log_named(const unsigned char *action_ptr, unsigned int action_len,
                                   const unsigned char *resource_ptr, unsigned int resource_len,
                                   int ok);

/* _audit.count() -> int  — total entries logged */
static mp_obj_t audit_count_fn(void) {
    return mp_obj_new_int(nexusai_audit_count());
}
MP_DEFINE_CONST_FUN_OBJ_0(audit_count_fn_obj, audit_count_fn);

/* _audit.export(max_entries) -> bytes
 *   Each entry is 16 bytes:
 *     [0..4]  timestamp (u32 LE)
 *     [4..8]  user_id   (u32 LE)
 *     [8..12] data_hash (u32 LE)
 *     [12]    action    (u8: 0=AuthAttempt..9=ImageProcess)
 *     [13]    result    (u8: 0=Success,1=Failure,2=Denied)
 *     [14..16] reserved (0x00)
 */
static mp_obj_t audit_export_fn(mp_obj_t max_obj) {
    unsigned int max_entries = (unsigned int)mp_obj_get_int(max_obj);
    if (max_entries == 0 || max_entries > 4096) {
        return mp_const_none;
    }

    /* Allocate buffer on the heap via m_new; freed when bytes object is GC'd. */
    size_t buf_size = (size_t)max_entries * 16u;
    unsigned char *buf = (unsigned char *)m_new(unsigned char, buf_size);
    if (!buf) {
        return mp_const_none;
    }

    unsigned int written = 0;
    int rc = nexusai_audit_export(buf, max_entries, &written);
    if (rc != 0 || written == 0) {
        m_del(unsigned char, buf, buf_size);
        return mp_const_none;
    }

    mp_obj_t result = mp_obj_new_bytes(buf, (size_t)written * 16u);
    m_del(unsigned char, buf, buf_size);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_1(audit_export_fn_obj, audit_export_fn);

/* _audit.log(action: str, resource: str, ok: int) -> None
 * Bridges Python-side agent audit events into the kernel audit log.
 * Silently ignores unknown action names (returns None either way) so callers
 * can call it without a try/except. */
static mp_obj_t audit_log_fn(mp_obj_t action_obj, mp_obj_t resource_obj, mp_obj_t ok_obj) {
    size_t action_len, resource_len;
    const char *action = mp_obj_str_get_data(action_obj, &action_len);
    const char *resource = mp_obj_str_get_data(resource_obj, &resource_len);
    int ok = mp_obj_get_int(ok_obj);
    (void)nexusai_audit_log_named((const unsigned char *)action, (unsigned int)action_len,
                                  (const unsigned char *)resource, (unsigned int)resource_len, ok);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_3(audit_log_fn_obj, audit_log_fn);

static const mp_rom_map_elem_t audit_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__audit)          },
    { MP_ROM_QSTR(MP_QSTR_count),    MP_ROM_PTR(&audit_count_fn_obj)      },
    { MP_ROM_QSTR(MP_QSTR_log),      MP_ROM_PTR(&audit_log_fn_obj)        },
    { MP_ROM_QSTR(MP_QSTR_export),   MP_ROM_PTR(&audit_export_fn_obj)     },
};
MP_DEFINE_CONST_DICT(audit_module_globals, audit_module_globals_table);

const mp_obj_module_t mp_module_audit = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&audit_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__audit, mp_module_audit);


// ─── Crypto Module (_crypto) ─────────────────────────────────────────────────
extern int nexusai_sha256(const unsigned char *data_ptr, unsigned int data_len,
                          unsigned char *out_ptr);

/* _crypto.sha256(data: bytes|str) -> bytes
 * 32-byte SHA-256 digest. Used by agent_os to tamper-detect installed tools. */
static mp_obj_t crypto_sha256_fn(mp_obj_t data_obj) {
    size_t data_len;
    const char *data = mp_obj_str_get_data(data_obj, &data_len);
    unsigned char out[32];
    int rc = nexusai_sha256((const unsigned char *)data, (unsigned int)data_len, out);
    if (rc != 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("_crypto.sha256: invalid input"));
    }
    return mp_obj_new_bytes(out, 32);
}
MP_DEFINE_CONST_FUN_OBJ_1(crypto_sha256_fn_obj, crypto_sha256_fn);

/* _crypto.sha256_new() -> object with update(buf), digest() -> bytes, copy().
 * The running state of the kernel's own hasher (2026-12-22, for hashlib): a
 * file is hashed piece by piece instead of being held in memory.  The state is
 * opaque here; Rust asserts at compile time that it fits and owns nothing. */
extern void nexusai_sha256_init(unsigned long long *state);
extern int  nexusai_sha256_update(unsigned long long *state, const unsigned char *data, size_t len);
extern void nexusai_sha256_digest(const unsigned long long *state, unsigned char *out);

typedef struct {
    mp_obj_base_t base;
    unsigned long long state[16];
} crypto_sha256_obj_t;
static const mp_obj_type_t crypto_sha256_type;

static mp_obj_t crypto_sha256_new(void) {
    crypto_sha256_obj_t *o = mp_obj_malloc(crypto_sha256_obj_t, &crypto_sha256_type);
    nexusai_sha256_init(o->state);
    return MP_OBJ_FROM_PTR(o);
}
MP_DEFINE_CONST_FUN_OBJ_0(crypto_sha256_new_obj, crypto_sha256_new);

static mp_obj_t crypto_sha256_update(mp_obj_t self_in, mp_obj_t data_obj) {
    crypto_sha256_obj_t *self = MP_OBJ_TO_PTR(self_in);
    mp_buffer_info_t buf;
    mp_get_buffer_raise(data_obj, &buf, MP_BUFFER_READ);
    if (buf.len != 0 && nexusai_sha256_update(self->state, buf.buf, buf.len) != 0) {
        mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("sha256: invalid input"));
    }
    return mp_const_none;
}
static MP_DEFINE_CONST_FUN_OBJ_2(crypto_sha256_update_obj, crypto_sha256_update);

static mp_obj_t crypto_sha256_digest(mp_obj_t self_in) {
    crypto_sha256_obj_t *self = MP_OBJ_TO_PTR(self_in);
    unsigned char out[32];
    nexusai_sha256_digest(self->state, out);
    return mp_obj_new_bytes(out, 32);
}
static MP_DEFINE_CONST_FUN_OBJ_1(crypto_sha256_digest_obj, crypto_sha256_digest);

static mp_obj_t crypto_sha256_copy(mp_obj_t self_in) {
    crypto_sha256_obj_t *self = MP_OBJ_TO_PTR(self_in);
    crypto_sha256_obj_t *o = mp_obj_malloc(crypto_sha256_obj_t, &crypto_sha256_type);
    memcpy(o->state, self->state, sizeof(o->state));
    return MP_OBJ_FROM_PTR(o);
}
static MP_DEFINE_CONST_FUN_OBJ_1(crypto_sha256_copy_obj, crypto_sha256_copy);

static const mp_rom_map_elem_t crypto_sha256_locals_table[] = {
    { MP_ROM_QSTR(MP_QSTR_update), MP_ROM_PTR(&crypto_sha256_update_obj) },
    { MP_ROM_QSTR(MP_QSTR_digest), MP_ROM_PTR(&crypto_sha256_digest_obj) },
    { MP_ROM_QSTR(MP_QSTR_copy),   MP_ROM_PTR(&crypto_sha256_copy_obj)   },
};
static MP_DEFINE_CONST_DICT(crypto_sha256_locals, crypto_sha256_locals_table);
static MP_DEFINE_CONST_OBJ_TYPE(
    crypto_sha256_type, MP_QSTR_sha256, MP_TYPE_FLAG_NONE,
    locals_dict, &crypto_sha256_locals);

/* _crypto.random_bytes(n) -> bytes from the kernel's generator (os.urandom).
 * Raises OSError when the entropy source is not healthy: never weak bytes. */
extern int nexusai_random_bytes(unsigned char *out, size_t len);
static mp_obj_t crypto_random_bytes(mp_obj_t n_obj) {
    mp_int_t n = mp_obj_get_int(n_obj);
    if (n < 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("negative argument not allowed"));
    }
    vstr_t vstr;
    vstr_init_len(&vstr, (size_t)n);
    /* Pieces: the generator's lock is not held for a whole large request. */
    for (size_t done = 0; done < (size_t)n;) {
        size_t part = MIN((size_t)n - done, (size_t)4096);
        if (nexusai_random_bytes((unsigned char *)vstr.buf + done, part) != 0) {
            mp_raise_msg(&mp_type_OSError, MP_ERROR_TEXT("no healthy entropy source"));
        }
        done += part;
    }
    return mp_obj_new_bytes_from_vstr(&vstr);
}
MP_DEFINE_CONST_FUN_OBJ_1(crypto_random_bytes_obj, crypto_random_bytes);

static const mp_rom_map_elem_t crypto_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__crypto)        },
    { MP_ROM_QSTR(MP_QSTR_sha256),   MP_ROM_PTR(&crypto_sha256_fn_obj)   },
    { MP_ROM_QSTR(MP_QSTR_sha256_new), MP_ROM_PTR(&crypto_sha256_new_obj) },
    { MP_ROM_QSTR(MP_QSTR_random_bytes), MP_ROM_PTR(&crypto_random_bytes_obj) },
};
MP_DEFINE_CONST_DICT(crypto_module_globals, crypto_module_globals_table);

const mp_obj_module_t mp_module__crypto = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&crypto_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__crypto, mp_module__crypto);

static mp_obj_t gui_screen_info(void) {
    unsigned int w = 0, h = 0;
    nexusai_gui_screen_info(&w, &h);
    mp_obj_t items[2] = { mp_obj_new_int(w), mp_obj_new_int(h) };
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_screen_info_obj, gui_screen_info);

/* _gui.display_refresh_hz() -> int (panel refresh rate, EDID-derived) */
extern unsigned int nexusai_gui_display_refresh_hz(void);
static mp_obj_t gui_display_refresh_hz(void) {
    return mp_obj_new_int(nexusai_gui_display_refresh_hz());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_display_refresh_hz_obj, gui_display_refresh_hz);

/* _gui.begin_frame() -> None */
static mp_obj_t gui_begin_frame(void) {
    nexusai_gui_begin_frame();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_begin_frame_obj, gui_begin_frame);

/* _gui.end_frame() -> None */
static mp_obj_t gui_end_frame(void) {
    nexusai_gui_end_frame();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_end_frame_obj, gui_end_frame);

/* _gui.set_background_active(bool) -> None : tell the kernel a background
 * GUI app owns the screen (run_background keep-alive), so the exec-epilogue
 * logo restore must leave the display alone while one is installed. */
static mp_obj_t gui_set_background_active(size_t n_args, const mp_obj_t *args) {
    /* 2026-11-04 hw-bus: optional 2nd arg = entries left in
     * gui._background_apps (the background-poll taint only clears when 0;
     * a 1-arg call reports "unknown" = 1, which never clears it). */
    int apps_left = n_args > 1 ? (int)mp_obj_get_int(args[1]) : 1;
    nexusai_gui_set_background_active(mp_obj_is_true(args[0]) ? 1 : 0, apps_left);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_set_background_active_obj, 1, 2, gui_set_background_active);

/* _gui.scene_snapshot() -> None : cache the composed scene for partials */
static mp_obj_t gui_scene_snapshot(void) {
    nexusai_gui_scene_snapshot();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_scene_snapshot_obj, gui_scene_snapshot);

/* _gui.scene_cache_valid() -> bool */
static mp_obj_t gui_scene_cache_valid(void) {
    return mp_obj_new_bool(nexusai_gui_scene_cache_valid());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_scene_cache_valid_obj, gui_scene_cache_valid);

/* _gui.scene_restore_rect(x, y, w, h) -> bool */
static mp_obj_t gui_scene_restore_rect(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    int ok = nexusai_gui_scene_restore_rect(
        (unsigned int)mp_obj_get_int(args[0]),
        (unsigned int)mp_obj_get_int(args[1]),
        (unsigned int)mp_obj_get_int(args[2]),
        (unsigned int)mp_obj_get_int(args[3]));
    return mp_obj_new_bool(ok);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_scene_restore_rect_obj, 4, 4, gui_scene_restore_rect);

/* _gui.scene_update_rect(x, y, w, h) -> bool
 * Sync the scene cache FROM the live pixels after a partial repaint. */
static mp_obj_t gui_scene_update_rect(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    int ok = nexusai_gui_scene_update_rect(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
        mp_obj_get_int(args[2]), mp_obj_get_int(args[3]));
    return mp_obj_new_bool(ok);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_scene_update_rect_obj, 4, 4, gui_scene_update_rect);

/* _gui.hittest_begin() -> None */
static mp_obj_t gui_hittest_begin(void) {
    nexusai_gui_hittest_begin();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_hittest_begin_obj, gui_hittest_begin);

/* _gui.hittest_add(id, x, y, w, h, z) -> None */
static mp_obj_t gui_hittest_add(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    nexusai_gui_hittest_add(
        (unsigned int)mp_obj_get_int(args[0]), mp_obj_get_int(args[1]), mp_obj_get_int(args[2]),
        mp_obj_get_int(args[3]), mp_obj_get_int(args[4]), mp_obj_get_int(args[5]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_hittest_add_obj, 6, 6, gui_hittest_add);

/* _gui.hittest_query(mx, my) -> int (widget id or -1) */
static mp_obj_t gui_hittest_query(mp_obj_t mx_in, mp_obj_t my_in) {
    return mp_obj_new_int(nexusai_gui_hittest_query(mp_obj_get_int(mx_in), mp_obj_get_int(my_in)));
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_hittest_query_obj, gui_hittest_query);

/* _gui.widget_cache_capture(id, x, y, w, h) -> None */
static mp_obj_t gui_widget_cache_capture(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    nexusai_gui_widget_cache_capture(mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
        mp_obj_get_int(args[2]), mp_obj_get_int(args[3]), mp_obj_get_int(args[4]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_widget_cache_capture_obj, 5, 5, gui_widget_cache_capture);

/* _gui.widget_cache_update_rect(id, wx, wy, ww, wh, dx, dy, dw, dh) -> bool
 * Patch widget id's cached composite from the current pixel buffer over the
 * damage rect; succeeds only when the cache matches (wx,wy,ww,wh). */
static mp_obj_t gui_widget_cache_update_rect(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    int ok = nexusai_gui_widget_cache_update_rect(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]), mp_obj_get_int(args[2]),
        mp_obj_get_int(args[3]), mp_obj_get_int(args[4]), mp_obj_get_int(args[5]),
        mp_obj_get_int(args[6]), mp_obj_get_int(args[7]), mp_obj_get_int(args[8]));
    return mp_obj_new_bool(ok);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_widget_cache_update_rect_obj, 9, 9, gui_widget_cache_update_rect);

/* _gui.idle_wait(budget_ms, seen_x, seen_y, seen_btns) -> None
 * Doze in WFE until input differs from the (seen_x, seen_y, seen_btns) the
 * step already processed, or the budget elapses. */
static mp_obj_t gui_idle_wait(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    nexusai_gui_idle_wait((unsigned int)mp_obj_get_int(args[0]),
        (unsigned int)mp_obj_get_int(args[1]), (unsigned int)mp_obj_get_int(args[2]),
        (unsigned int)mp_obj_get_int(args[3]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_idle_wait_obj, 4, 4, gui_idle_wait);

/* _gui.frame_rect(x, y, w, h) -> None
 * Register an exact rect for this frame's present; end_frame() then flushes
 * only the registered rects instead of full-width dirty row bands. */
static mp_obj_t gui_frame_rect(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    nexusai_gui_frame_rect(mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
        mp_obj_get_int(args[2]), mp_obj_get_int(args[3]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_frame_rect_obj, 4, 4, gui_frame_rect);

/* _gui.widget_cache_blit(id, x, y, w, h) -> bool */
static mp_obj_t gui_widget_cache_blit(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    return mp_obj_new_bool(nexusai_gui_widget_cache_blit(mp_obj_get_int(args[0]),
        mp_obj_get_int(args[1]), mp_obj_get_int(args[2]), mp_obj_get_int(args[3]),
        mp_obj_get_int(args[4])));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_widget_cache_blit_obj, 5, 5, gui_widget_cache_blit);

/* _gui.widget_cache_hover(id, sx, sy, sw, sh, tint) -> bool
 * Repaint a sub-rect of widget id's cached composite (tint=0 restores the
 * clean pixels, nonzero ARGB blends a hover highlight) and flush it. */
static mp_obj_t gui_widget_cache_hover(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    return mp_obj_new_bool(nexusai_gui_widget_cache_hover(mp_obj_get_int(args[0]),
        mp_obj_get_int(args[1]), mp_obj_get_int(args[2]), mp_obj_get_int(args[3]),
        mp_obj_get_int(args[4]), (unsigned int)mp_obj_get_int(args[5])));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_widget_cache_hover_obj, 6, 6, gui_widget_cache_hover);

/* _gui.widget_cache_clear() -> None */
static mp_obj_t gui_widget_cache_clear(void) {
    nexusai_gui_widget_cache_clear();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_widget_cache_clear_obj, gui_widget_cache_clear);

/* _gui.theme_set(idx, color) -> None */
static mp_obj_t gui_theme_set(mp_obj_t idx_in, mp_obj_t color_in) {
    nexusai_gui_theme_set((unsigned int)mp_obj_get_int(idx_in),
                          (unsigned int)mp_obj_get_int(color_in));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_theme_set_obj, gui_theme_set);

/* _gui.draw_metric_card(x,y,w,h,scale,desktop,active,progress,accent,title,value,subtitle) */
static mp_obj_t gui_draw_metric_card(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    size_t tl = 0, vl = 0, sl = 0;
    const char *t = mp_obj_str_get_data(args[9], &tl);
    const char *v = mp_obj_str_get_data(args[10], &vl);
    const char *s = mp_obj_str_get_data(args[11], &sl);
    nexusai_gui_draw_metric_card(
        (unsigned int)mp_obj_get_int(args[0]), (unsigned int)mp_obj_get_int(args[1]),
        (unsigned int)mp_obj_get_int(args[2]), (unsigned int)mp_obj_get_int(args[3]),
        (unsigned int)mp_obj_get_int(args[4]), (unsigned int)mp_obj_get_int(args[5]),
        (unsigned int)mp_obj_get_int(args[6]), (unsigned int)mp_obj_get_int(args[7]),
        (unsigned int)mp_obj_get_int(args[8]),
        (const unsigned char *)t, (unsigned int)tl,
        (const unsigned char *)v, (unsigned int)vl,
        (const unsigned char *)s, (unsigned int)sl);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_metric_card_obj, 12, 12, gui_draw_metric_card);

/* _gui.draw_rows_card(x,y,w,h,scale,desktop,accent,active_row,title,badge,footer,rows)
 * rows: list of (label, status, color) tuples — the row loop runs here in C so
 * Python makes a single call. */
static mp_obj_t gui_draw_rows_card(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    unsigned int x = mp_obj_get_int(args[0]), y = mp_obj_get_int(args[1]);
    unsigned int w = mp_obj_get_int(args[2]), h = mp_obj_get_int(args[3]);
    unsigned int scale = mp_obj_get_int(args[4]), desktop = mp_obj_get_int(args[5]);
    unsigned int accent = mp_obj_get_int(args[6]), active_row = mp_obj_get_int(args[7]);
    size_t tl = 0, bl = 0, fl = 0;
    const char *t = mp_obj_str_get_data(args[8], &tl);
    const char *b = mp_obj_str_get_data(args[9], &bl);
    const char *f = mp_obj_str_get_data(args[10], &fl);
    nexusai_gui_rows_card_frame(x, y, w, h, scale, desktop, accent,
        (const unsigned char *)t, tl, (const unsigned char *)b, bl, (const unsigned char *)f, fl);
    size_t n = 0; mp_obj_t *items = NULL;
    mp_obj_get_array(args[11], &n, &items);
    /* Row capacity is bounded by the card body; clamp defensively. */
    if (n > 64) n = 64;
    for (size_t i = 0; i < n; i++) {
        size_t rn = 0; mp_obj_t *row = NULL;
        mp_obj_get_array(items[i], &rn, &row);
        if (rn < 3) continue;
        size_t ll = 0, sl = 0;
        const char *label = mp_obj_str_get_data(row[0], &ll);
        const char *status = mp_obj_str_get_data(row[1], &sl);
        unsigned int color = mp_obj_get_int(row[2]);
        nexusai_gui_rows_card_row(x, y, w, scale, accent, active_row, i, n, color,
            (const unsigned char *)label, ll, (const unsigned char *)status, sl);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_rows_card_obj, 12, 12, gui_draw_rows_card);

/* _gui.draw_log_card(x,y,w,h,scale,desktop,accent,active_row,title,badge,lines)
 * lines: list of (text, color) tuples. */
static mp_obj_t gui_draw_log_card(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    unsigned int x = mp_obj_get_int(args[0]), y = mp_obj_get_int(args[1]);
    unsigned int w = mp_obj_get_int(args[2]), h = mp_obj_get_int(args[3]);
    unsigned int scale = mp_obj_get_int(args[4]), desktop = mp_obj_get_int(args[5]);
    unsigned int accent = mp_obj_get_int(args[6]), active_row = mp_obj_get_int(args[7]);
    size_t tl = 0, bl = 0;
    const char *t = mp_obj_str_get_data(args[8], &tl);
    const char *b = mp_obj_str_get_data(args[9], &bl);
    nexusai_gui_log_card_frame(x, y, w, h, scale, desktop, accent,
        (const unsigned char *)t, tl, (const unsigned char *)b, bl);
    size_t n = 0; mp_obj_t *items = NULL;
    mp_obj_get_array(args[10], &n, &items);
    if (n > 64) n = 64;
    for (size_t i = 0; i < n; i++) {
        size_t rn = 0; mp_obj_t *row = NULL;
        mp_obj_get_array(items[i], &rn, &row);
        if (rn < 2) continue;
        size_t xl = 0;
        const char *txt = mp_obj_str_get_data(row[0], &xl);
        unsigned int color = mp_obj_get_int(row[1]);
        nexusai_gui_log_card_line(x, y, w, scale, accent, active_row, i, n, color,
            (const unsigned char *)txt, xl);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_log_card_obj, 11, 11, gui_draw_log_card);

/* _gui.draw_button(x,y,w,h,uiscale,textscale,flags,base_bg,base_fg,label) */
static mp_obj_t gui_draw_button2(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    size_t ll = 0;
    const char *l = mp_obj_str_get_data(args[9], &ll);
    nexusai_gui_draw_button2(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]), mp_obj_get_int(args[2]), mp_obj_get_int(args[3]),
        mp_obj_get_int(args[4]), mp_obj_get_int(args[5]), mp_obj_get_int(args[6]),
        mp_obj_get_int(args[7]), mp_obj_get_int(args[8]), (const unsigned char *)l, ll);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_button2_obj, 10, 10, gui_draw_button2);

/* _gui.draw_progress(x,y,w,h,uiscale,flags,value,base_bg,base_fg) */
static mp_obj_t gui_draw_progress(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    nexusai_gui_draw_progress(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]), mp_obj_get_int(args[2]), mp_obj_get_int(args[3]),
        mp_obj_get_int(args[4]), mp_obj_get_int(args[5]), mp_obj_get_int(args[6]),
        mp_obj_get_int(args[7]), mp_obj_get_int(args[8]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_progress_obj, 9, 9, gui_draw_progress);

/* _gui.draw_check(x,y,h,box_sz,uiscale,textscale,flags,label) */
static mp_obj_t gui_draw_check(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    size_t ll = 0;
    const char *l = mp_obj_str_get_data(args[7], &ll);
    nexusai_gui_draw_check(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]), mp_obj_get_int(args[2]), mp_obj_get_int(args[3]),
        mp_obj_get_int(args[4]), mp_obj_get_int(args[5]), mp_obj_get_int(args[6]),
        (const unsigned char *)l, ll);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_check_obj, 8, 8, gui_draw_check);

/* _gui.fill_rect(x, y, w, h, color) -> None */
static mp_obj_t gui_fill_rect(size_t n_args, const mp_obj_t *args) {
    unsigned int x = mp_obj_get_int(args[0]);
    unsigned int y = mp_obj_get_int(args[1]);
    unsigned int w = mp_obj_get_int(args[2]);
    unsigned int h = mp_obj_get_int(args[3]);
    unsigned int c = mp_obj_get_int(args[4]);
    nexusai_gui_fill_rect(x, y, w, h, c);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_fill_rect_obj, 5, 5, gui_fill_rect);

/* _gui.clear(color) -> None */
static mp_obj_t gui_clear(mp_obj_t color_obj) {
    unsigned int c = mp_obj_get_int(color_obj);
    nexusai_gui_clear(c);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_clear_obj, gui_clear);

/* _gui.draw_text(x, y, text, fg, bg=0, scale=1) -> end_x */
static mp_obj_t gui_draw_text(size_t n_args, const mp_obj_t *args) {
    unsigned int x  = mp_obj_get_int(args[0]);
    unsigned int y  = mp_obj_get_int(args[1]);
    size_t tlen;
    const char *txt = mp_obj_str_get_data(args[2], &tlen);
    unsigned int fg = mp_obj_get_int(args[3]);
    unsigned int bg = (n_args > 4) ? mp_obj_get_int(args[4]) : 0;
    unsigned int sc = (n_args > 5) ? mp_obj_get_int(args[5]) : 1;
    unsigned int end_x = nexusai_gui_draw_text(
        x, y, (const unsigned char *)txt, (unsigned int)tlen, fg, bg, sc);
    return mp_obj_new_int(end_x);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_text_obj, 4, 6, gui_draw_text);

/* _gui.text_width(text, scale=1) -> pixel width of `text` at `scale`
   (matches what draw_text advances: wide/CJK glyphs count two cells and
   Arabic shaping is accounted for; 0 on invalid input). */
static mp_obj_t gui_text_width(size_t n_args, const mp_obj_t *args) {
    size_t tlen;
    const char *txt = mp_obj_str_get_data(args[0], &tlen);
    unsigned int sc = (n_args > 1) ? mp_obj_get_int(args[1]) : 1;
    unsigned int w = nexusai_gui_text_width(
        (const unsigned char *)txt, (unsigned int)tlen, sc);
    return mp_obj_new_int(w);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_text_width_obj, 1, 2, gui_text_width);

/* Font library (2026-11-28).
   _gui.draw_text_font(x, y, text, fg, bg, scale, font, bold=False) -> end_x
   Like draw_text, in a font-pack family (`font list` on the console).  A
   family that is not installed draws in the builtin font. */
static mp_obj_t gui_draw_text_font(size_t n_args, const mp_obj_t *args) {
    unsigned int x  = mp_obj_get_int(args[0]);
    unsigned int y  = mp_obj_get_int(args[1]);
    size_t tlen;
    const char *txt = mp_obj_str_get_data(args[2], &tlen);
    unsigned int fg = mp_obj_get_int(args[3]);
    unsigned int bg = mp_obj_get_int(args[4]);
    unsigned int sc = mp_obj_get_int(args[5]);
    size_t flen;
    const char *font = mp_obj_str_get_data(args[6], &flen);
    unsigned int bold = (n_args > 7) ? mp_obj_is_true(args[7]) : 0;
    unsigned int end_x = nexusai_gui_draw_text_font(
        x, y, (const unsigned char *)txt, (unsigned int)tlen, fg, bg, sc,
        (const unsigned char *)font, (unsigned int)flen, bold);
    return mp_obj_new_int(end_x);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_text_font_obj, 7, 8, gui_draw_text_font);

/* _gui.text_width_font(text, scale, font, bold=False) -> pixel width */
static mp_obj_t gui_text_width_font(size_t n_args, const mp_obj_t *args) {
    size_t tlen;
    const char *txt = mp_obj_str_get_data(args[0], &tlen);
    unsigned int sc = mp_obj_get_int(args[1]);
    size_t flen;
    const char *font = mp_obj_str_get_data(args[2], &flen);
    unsigned int bold = (n_args > 3) ? mp_obj_is_true(args[3]) : 0;
    unsigned int w = nexusai_gui_text_width_font(
        (const unsigned char *)txt, (unsigned int)tlen, sc,
        (const unsigned char *)font, (unsigned int)flen, bold);
    return mp_obj_new_int(w);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_text_width_font_obj, 3, 4, gui_text_width_font);

/* _gui.fonts() -> list of family names; the first is always 'builtin'. */
static mp_obj_t gui_fonts(void) {
    mp_obj_t list = mp_obj_new_list(0, NULL);
    unsigned char name[32];
    for (unsigned int i = 0; i < 32; i++) {
        unsigned int n = nexusai_gui_font_name(i, name, sizeof(name));
        if (n == 0) {
            break;
        }
        mp_obj_list_append(list, mp_obj_new_str((const char *)name, n));
    }
    return list;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_fonts_obj, gui_fonts);

/* _gui.draw_button(x, y, w, h, label, pressed=False) -> None */
static mp_obj_t gui_draw_button(size_t n_args, const mp_obj_t *args) {
    unsigned int x = mp_obj_get_int(args[0]);
    unsigned int y = mp_obj_get_int(args[1]);
    unsigned int w = mp_obj_get_int(args[2]);
    unsigned int h = mp_obj_get_int(args[3]);
    size_t llen;
    const char *lbl = mp_obj_str_get_data(args[4], &llen);
    unsigned int pressed = (n_args > 5) ? mp_obj_is_true(args[5]) : 0;
    nexusai_gui_draw_button(x, y, w, h,
        (const unsigned char *)lbl, (unsigned int)llen, pressed);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_button_obj, 5, 6, gui_draw_button);

/* _gui.message_box(title, message) -> None */
static mp_obj_t gui_message_box(mp_obj_t title_obj, mp_obj_t msg_obj) {
    size_t tlen, mlen;
    const char *title = mp_obj_str_get_data(title_obj, &tlen);
    const char *msg   = mp_obj_str_get_data(msg_obj, &mlen);
    unsigned int sw = 0, sh = 0;
    nexusai_gui_screen_info(&sw, &sh);
    nexusai_gui_message_box(
        (const unsigned char *)title, (unsigned int)tlen,
        (const unsigned char *)msg,   (unsigned int)mlen,
        sw, sh);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_message_box_obj, gui_message_box);

/* _gui.mouse() -> (x, y, buttons) */
static mp_obj_t gui_mouse(void) {
    unsigned int x = 0, y = 0, btns = 0;
    nexusai_gui_mouse_state(&x, &y, &btns);
    mp_obj_t items[3] = {
        mp_obj_new_int(x), mp_obj_new_int(y), mp_obj_new_int(btns)
    };
    return mp_obj_new_tuple(3, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_mouse_obj, gui_mouse);

/* _gui.mouse_state_word() -> packed small-int: x | (y << 13) | (buttons << 26)
   x/y are clamped to 13 bits (0..8191) so the packed value stays within
   MicroPython small-int range on constrained builds. */
static mp_obj_t gui_mouse_state_word(void) {
    unsigned int x = 0, y = 0, btns = 0;
    nexusai_gui_mouse_state(&x, &y, &btns);
    mp_uint_t packed =
        ((mp_uint_t)(btns & 0x7u) << 26) |
        ((mp_uint_t)(y & 0x1FFFu) << 13) |
        (mp_uint_t)(x & 0x1FFFu);
    return mp_obj_new_int_from_uint(packed);
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_mouse_state_word_obj, gui_mouse_state_word);

/* _gui.draw_raised(x, y, w, h) -> None */
static mp_obj_t gui_draw_raised(size_t n_args, const mp_obj_t *args) {
    nexusai_gui_draw_raised(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
        mp_obj_get_int(args[2]), mp_obj_get_int(args[3]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_raised_obj, 4, 4, gui_draw_raised);

/* _gui.draw_sunken(x, y, w, h) -> None */
static mp_obj_t gui_draw_sunken(size_t n_args, const mp_obj_t *args) {
    nexusai_gui_draw_sunken(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
        mp_obj_get_int(args[2]), mp_obj_get_int(args[3]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_sunken_obj, 4, 4, gui_draw_sunken);

/* _gui.draw_rgb(x, y, w, h, data) -> None */
static mp_obj_t gui_draw_rgb(size_t n_args, const mp_obj_t *args) {
    unsigned int x = mp_obj_get_int(args[0]);
    unsigned int y = mp_obj_get_int(args[1]);
    unsigned int w = mp_obj_get_int(args[2]);
    unsigned int h = mp_obj_get_int(args[3]);
    mp_buffer_info_t bufinfo;
    mp_get_buffer_raise(args[4], &bufinfo, MP_BUFFER_READ);
    int rc = nexusai_gui_draw_rgb(x, y, w, h,
        (const unsigned char *)bufinfo.buf, (unsigned int)bufinfo.len);
    if (rc != 0) {
        mp_raise_msg(&mp_type_ValueError, MP_ERROR_TEXT("gui: buffer too small"));
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_rgb_obj, 5, 5, gui_draw_rgb);

/* _gui.fill_rounded_rect(x, y, w, h, radius, color) -> None */
static mp_obj_t gui_fill_rounded_rect(size_t n_args, const mp_obj_t *args) {
    nexusai_gui_fill_rounded_rect(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
        mp_obj_get_int(args[2]), mp_obj_get_int(args[3]),
        mp_obj_get_int(args[4]), mp_obj_get_int(args[5]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_fill_rounded_rect_obj, 6, 6, gui_fill_rounded_rect);

/* _gui.fill_gradient_v(x, y, w, h, top_color, bot_color) -> None */
static mp_obj_t gui_fill_gradient_v(size_t n_args, const mp_obj_t *args) {
    nexusai_gui_fill_gradient_v(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
        mp_obj_get_int(args[2]), mp_obj_get_int(args[3]),
        mp_obj_get_int(args[4]), mp_obj_get_int(args[5]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_fill_gradient_v_obj, 6, 6, gui_fill_gradient_v);

/* _gui.draw_shadow(x, y, w, h, offset, layers) -> None */
static mp_obj_t gui_draw_shadow(size_t n_args, const mp_obj_t *args) {
    nexusai_gui_draw_shadow(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
        mp_obj_get_int(args[2]), mp_obj_get_int(args[3]),
        mp_obj_get_int(args[4]), mp_obj_get_int(args[5]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_shadow_obj, 6, 6, gui_draw_shadow);

/* _gui.draw_hline(x, y, length, color) -> None */
static mp_obj_t gui_draw_hline(size_t n_args, const mp_obj_t *args) {
    nexusai_gui_draw_hline(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
        mp_obj_get_int(args[2]), mp_obj_get_int(args[3]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_hline_obj, 4, 4, gui_draw_hline);

/* _gui.draw_vline(x, y, length, color) -> None */
static mp_obj_t gui_draw_vline(size_t n_args, const mp_obj_t *args) {
    nexusai_gui_draw_vline(
        mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
        mp_obj_get_int(args[2]), mp_obj_get_int(args[3]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_vline_obj, 4, 4, gui_draw_vline);

/* _gui.pop_key() -> (code, pressed) or None */
static mp_obj_t gui_pop_key(void) {
    unsigned int code = 0, pressed = 0;
    int rc = nexusai_gui_pop_key(&code, &pressed);
    if (rc == 0) {
        return mp_const_none;
    }
    mp_obj_t items[2] = { mp_obj_new_int(code), mp_obj_new_int(pressed) };
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_pop_key_obj, gui_pop_key);

/* _gui.keys_at_open(any_key=False): a new window ignores ESC / ENTER / SPACE
 * still held from the window before, until that key's release was read.
 * any_key: every key, for a view that any key closes. */
extern void nexusai_gui_keys_at_open(int any_key);
static mp_obj_t gui_keys_at_open(size_t n_args, const mp_obj_t *args) {
    nexusai_gui_keys_at_open(n_args > 0 && mp_obj_is_true(args[0]));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_keys_at_open_obj, 0, 1, gui_keys_at_open);

/* _gui.is_key_down(code) -> bool */
static mp_obj_t gui_is_key_down(mp_obj_t code_obj) {
    unsigned int code = mp_obj_get_int(code_obj);
    return mp_obj_new_bool(nexusai_gui_is_key_down(code));
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_is_key_down_obj, gui_is_key_down);

/* Live screen dimensions as scalars.
 *
 * get_screen_size() already returns the pair, but using it forces a script to
 * bind module-level state (`_W, _H = _gui.get_screen_size()`) before it can
 * draw.  That binding is the single most-dropped line in generated GUI code,
 * and a dropped one is a NameError on the first frame.  These read the same
 * live vga::status() the pair does, so multi-display and 4K stay correct --
 * a value cached at import would go stale after set_display(). */
static mp_obj_t gui_screen_w(void) {
    unsigned int w = 0, h = 0;
    nexusai_gui_screen_info(&w, &h);
    (void)h;
    return mp_obj_new_int(w);
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_screen_w_obj, gui_screen_w);

static mp_obj_t gui_screen_h(void) {
    unsigned int w = 0, h = 0;
    nexusai_gui_screen_info(&w, &h);
    (void)w;
    return mp_obj_new_int(h);
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_screen_h_obj, gui_screen_h);

/* Printable character for a key event, or None.
 *
 * Replaces the hand-written scancode->character dict every generated text GUI
 * used to carry.  That dict was a second, partial model of the keyboard: it
 * had no Caps Lock, a separate shift table, and no keypad.  This delegates to
 * the kernel's own mapper, so shift/caps/numlock behave exactly as they do in
 * the console and as _gui.is_key_down() reports.
 *
 * `pressed` is required, not optional: the kernel mapper advances Caps Lock
 * as a side effect, and pop_key() is a consuming pop, so answering for a key
 * RELEASE too would toggle Caps Lock twice and invert it. */
static mp_obj_t gui_key_char(mp_obj_t code_obj, mp_obj_t pressed_obj) {
    unsigned int code = mp_obj_get_int(code_obj);
    unsigned int pressed = mp_obj_get_int(pressed_obj);
    int ch = nexusai_gui_key_char(code, pressed);
    if (ch < 0) {
        return mp_const_none;
    }
    char one = (char)ch;
    return mp_obj_new_str(&one, 1);
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_key_char_obj, gui_key_char);

/* _gui.set_display(id) -> None
 * Route all subsequent _gui.* draw calls to the given physical display (0-based).
 * Call this at the start of each App.redraw() before begin_frame(). */
static mp_obj_t gui_set_display(mp_obj_t id_obj) {
    unsigned int id = mp_obj_get_int(id_obj);
    nexusai_gui_set_active_display(id);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_set_display_obj, gui_set_display);

/* _gui.screen_count() -> int
 * Returns the number of successfully initialised display outputs (always >= 1). */
static mp_obj_t gui_screen_count(void) {
    return mp_obj_new_int((mp_int_t)nexusai_gui_screen_count());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_screen_count_obj, gui_screen_count);

/* _gui.set_theme(index) -> None */
static mp_obj_t gui_set_theme(mp_obj_t idx_obj) {
    nexusai_gui_set_theme((unsigned int)mp_obj_get_int(idx_obj));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_set_theme_obj, gui_set_theme);

/* _gui.cycle_theme() -> int */
static mp_obj_t gui_cycle_theme(void) {
    return mp_obj_new_int((mp_int_t)nexusai_gui_cycle_theme());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_cycle_theme_obj, gui_cycle_theme);

/* _gui.theme_count() -> int */
static mp_obj_t gui_theme_count(void) {
    return mp_obj_new_int((mp_int_t)nexusai_gui_theme_count());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_theme_count_obj, gui_theme_count);

/* _gui.set_custom_theme_color(field, color) -> None */
static mp_obj_t gui_set_custom_theme_color(mp_obj_t field_obj, mp_obj_t color_obj) {
    nexusai_gui_set_custom_theme_color((unsigned int)mp_obj_get_int(field_obj),
                                      (unsigned int)mp_obj_get_int(color_obj));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_set_custom_theme_color_obj, gui_set_custom_theme_color);

/* _gui.get_theme_color(field) -> int */
static mp_obj_t gui_get_theme_color(mp_obj_t field_obj) {
    return mp_obj_new_int((mp_int_t)nexusai_gui_get_theme_color((unsigned int)mp_obj_get_int(field_obj)));
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_get_theme_color_obj, gui_get_theme_color);

/* _gui.init_custom_theme(base_index) -> None */
static mp_obj_t gui_init_custom_theme(mp_obj_t idx_obj) {
    nexusai_gui_init_custom_theme((unsigned int)mp_obj_get_int(idx_obj));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_init_custom_theme_obj, gui_init_custom_theme);

/* _gui.apply_custom_theme() -> None */
static mp_obj_t gui_apply_custom_theme(void) {
    nexusai_gui_apply_custom_theme();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_apply_custom_theme_obj, gui_apply_custom_theme);

/* _gui.deactivate_custom_theme() -> None */
static mp_obj_t gui_deactivate_custom_theme(void) {
    nexusai_gui_deactivate_custom_theme();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_deactivate_custom_theme_obj, gui_deactivate_custom_theme);

/* _gui.add_icon(x, y, label, kind=0) -> int */
static mp_obj_t gui_add_icon(size_t n_args, const mp_obj_t *args) {
    unsigned int x = (unsigned int)mp_obj_get_int(args[0]);
    unsigned int y = (unsigned int)mp_obj_get_int(args[1]);
    size_t llen;
    const char *label = mp_obj_str_get_data(args[2], &llen);
    unsigned int kind = (n_args > 3) ? (unsigned int)mp_obj_get_int(args[3]) : 0;
    return mp_obj_new_int(nexusai_gui_add_icon(x, y, (const unsigned char *)label,
                                              (unsigned int)llen, kind));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_add_icon_obj, 3, 4, gui_add_icon);

/* _gui.remove_icon(index) -> bool */
static mp_obj_t gui_remove_icon(mp_obj_t idx_obj) {
    return mp_obj_new_bool(nexusai_gui_remove_icon((unsigned int)mp_obj_get_int(idx_obj)) != 0);
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_remove_icon_obj, gui_remove_icon);

/* _gui.icon_count() -> int */
static mp_obj_t gui_icon_count(void) {
    return mp_obj_new_int((mp_int_t)nexusai_gui_icon_count());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_icon_count_obj, gui_icon_count);

/* _gui.add_window(x, y, w, h, title) -> int */
static mp_obj_t gui_add_window(size_t n_args, const mp_obj_t *args) {
    unsigned int x = (unsigned int)mp_obj_get_int(args[0]);
    unsigned int y = (unsigned int)mp_obj_get_int(args[1]);
    unsigned int w = (unsigned int)mp_obj_get_int(args[2]);
    unsigned int h = (unsigned int)mp_obj_get_int(args[3]);
    size_t tlen;
    const char *title = mp_obj_str_get_data(args[4], &tlen);
    return mp_obj_new_int(nexusai_gui_add_window(x, y, w, h,
                                                (const unsigned char *)title,
                                                (unsigned int)tlen));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_add_window_obj, 5, 5, gui_add_window);

/* _gui.close_window(index) -> bool */
static mp_obj_t gui_close_window(mp_obj_t idx_obj) {
    return mp_obj_new_bool(nexusai_gui_close_window((unsigned int)mp_obj_get_int(idx_obj)) != 0);
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_close_window_obj, gui_close_window);

/* _gui.move_window(index, x, y) -> bool */
static mp_obj_t gui_move_window(size_t n_args, const mp_obj_t *args) {
    return mp_obj_new_bool(nexusai_gui_move_window((unsigned int)mp_obj_get_int(args[0]),
                                                  (unsigned int)mp_obj_get_int(args[1]),
                                                  (unsigned int)mp_obj_get_int(args[2])) != 0);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_move_window_obj, 3, 3, gui_move_window);

/* _gui.resize_window(index, w, h) -> bool */
static mp_obj_t gui_resize_window(size_t n_args, const mp_obj_t *args) {
    return mp_obj_new_bool(nexusai_gui_resize_window((unsigned int)mp_obj_get_int(args[0]),
                                                    (unsigned int)mp_obj_get_int(args[1]),
                                                    (unsigned int)mp_obj_get_int(args[2])) != 0);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_resize_window_obj, 3, 3, gui_resize_window);

/* _gui.set_window_title(index, title) -> bool */
static mp_obj_t gui_set_window_title(mp_obj_t idx_obj, mp_obj_t title_obj) {
    size_t tlen;
    const char *title = mp_obj_str_get_data(title_obj, &tlen);
    return mp_obj_new_bool(nexusai_gui_set_window_title((unsigned int)mp_obj_get_int(idx_obj),
                                                       (const unsigned char *)title,
                                                       (unsigned int)tlen) != 0);
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_set_window_title_obj, gui_set_window_title);

/* _gui.window_count() -> int */
static mp_obj_t gui_window_count(void) {
    return mp_obj_new_int((mp_int_t)nexusai_gui_window_count());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_window_count_obj, gui_window_count);

/* _gui.get_window_geom(index) -> (x, y, w, h) */
static mp_obj_t gui_get_window_geom(mp_obj_t idx_obj) {
    unsigned int x = 0, y = 0, w = 0, h = 0;
    nexusai_gui_get_window_geom((unsigned int)mp_obj_get_int(idx_obj), &x, &y, &w, &h);
    mp_obj_t items[4] = {
        mp_obj_new_int(x), mp_obj_new_int(y), mp_obj_new_int(w), mp_obj_new_int(h)
    };
    return mp_obj_new_tuple(4, items);
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_get_window_geom_obj, gui_get_window_geom);

/* _gui.mark_dirty() -> None */
static mp_obj_t gui_mark_dirty(void) {
    nexusai_gui_mark_dirty();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_mark_dirty_obj, gui_mark_dirty);

/* _gui.focus_window(index) -> bool  — activate and raise a window */
static mp_obj_t gui_focus_window(mp_obj_t idx_obj) {
    return mp_obj_new_bool(
        nexusai_gui_focus_window((unsigned int)mp_obj_get_int(idx_obj)) != 0);
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_focus_window_obj, gui_focus_window);

/* _gui.active_window() -> int  — index of focused window, or -1 */
static mp_obj_t gui_active_window(void) {
    unsigned int idx = nexusai_gui_active_window();
    /* u32::MAX (0xFFFFFFFF) means none — return -1 to Python */
    return mp_obj_new_int(idx == 0xFFFFFFFFu ? -1 : (mp_int_t)idx);
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_active_window_obj, gui_active_window);

/* _gui.get_screen_size() -> (w, h) */
static mp_obj_t gui_get_screen_size(void) {
    unsigned int w = 0, h = 0;
    nexusai_gui_get_screen_size(&w, &h);
    mp_obj_t items[2] = { mp_obj_new_int(w), mp_obj_new_int(h) };
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_get_screen_size_obj, gui_get_screen_size);

// ─── Responsive layout / frame helpers ───────────────────────────────────────

static mp_obj_t gui_responsive_width(void) {
    return mp_obj_new_int(nexusai_gui_responsive_width());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_responsive_width_obj, gui_responsive_width);

static mp_obj_t gui_responsive_height(void) {
    return mp_obj_new_int(nexusai_gui_responsive_height());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_responsive_height_obj, gui_responsive_height);

static mp_obj_t gui_content_padding(void) {
    return mp_obj_new_int(nexusai_gui_content_padding());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_content_padding_obj, gui_content_padding);

/* _gui.grid_layout() -> (cols, gap, pad) */
static mp_obj_t gui_grid_layout(void) {
    unsigned int cols = 0, gap = 0, pad = 0;
    nexusai_gui_grid_layout(&cols, &gap, &pad);
    mp_obj_t items[3] = { mp_obj_new_int(cols), mp_obj_new_int(gap), mp_obj_new_int(pad) };
    return mp_obj_new_tuple(3, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_grid_layout_obj, gui_grid_layout);

static mp_obj_t gui_advance_frame(void) {
    nexusai_gui_advance_frame();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_advance_frame_obj, gui_advance_frame);

static mp_obj_t gui_is_input_responsive(void) {
    return mp_obj_new_bool(nexusai_gui_is_input_responsive());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_is_input_responsive_obj, gui_is_input_responsive);

/* Wrapping 30-bit ticks (MicroPython convention): this build has no bignum
 * (MICROPY_LONGINT_IMPL none), so a raw microseconds-since-boot value raises
 * OverflowError('small int overflow') on the FIRST call minutes after boot —
 * which silently demoted the whole GUI to the fake +16/call soft ticker.
 * Callers must use a wrap-aware ticks_diff (see gui.py). */
#define NEXUSAI_TICKS_MASK 0x3FFFFFFFULL

static mp_obj_t gui_monotonic_us(void) {
    return mp_obj_new_int((mp_int_t)(nexusai_gui_monotonic_us() & NEXUSAI_TICKS_MASK));
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_monotonic_us_obj, gui_monotonic_us);

/* Milliseconds variant: wraps every ~12.4 days instead of ~17.9 minutes —
 * the event loop's ticks_ms base. */
static mp_obj_t gui_monotonic_ms(void) {
    return mp_obj_new_int((mp_int_t)((nexusai_gui_monotonic_us() / 1000ULL) & NEXUSAI_TICKS_MASK));
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_monotonic_ms_obj, gui_monotonic_ms);

static mp_obj_t gui_hwbar(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    return mp_obj_new_int(nexusai_gui_hwbar(
        (unsigned int)mp_obj_get_int(args[0]),
        (unsigned int)mp_obj_get_int(args[1]),
        (unsigned int)mp_obj_get_int(args[2]),
        (unsigned int)mp_obj_get_int(args[3]),
        (unsigned int)mp_obj_get_int(args[4]),
        (unsigned int)mp_obj_get_int(args[5]),
        (unsigned int)mp_obj_get_int(args[6])));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_hwbar_obj, 7, 7, gui_hwbar);

static mp_obj_t gui_hwbar_off(void) {
    return mp_obj_new_int(nexusai_gui_hwbar_off());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_hwbar_off_obj, gui_hwbar_off);

static mp_obj_t gui_hwbar_setup(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    return mp_obj_new_int(nexusai_gui_hwbar_setup(
        (unsigned int)mp_obj_get_int(args[0]),
        (unsigned int)mp_obj_get_int(args[1]),
        (unsigned int)mp_obj_get_int(args[2]),
        (unsigned int)mp_obj_get_int(args[3])));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_hwbar_setup_obj, 4, 4, gui_hwbar_setup);

static mp_obj_t gui_hwbar_paint(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    return mp_obj_new_int(nexusai_gui_hwbar_paint(
        (unsigned int)mp_obj_get_int(args[0]),
        (unsigned int)mp_obj_get_int(args[1]),
        (unsigned int)mp_obj_get_int(args[2])));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_hwbar_paint_obj, 3, 3, gui_hwbar_paint);

static mp_obj_t gui_record_user_action(void) {
    nexusai_gui_record_user_action();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_record_user_action_obj, gui_record_user_action);

/* _gui.do_not_interrupt(flag) (cert-sync fix round 3, 2026-11-26): no
 * scheduled background job (the trust-bundle check-in) may hold the core
 * under this app until it clears the flag or its script ends. */
static mp_obj_t gui_do_not_interrupt(mp_obj_t flag) {
    nexusai_gui_set_do_not_interrupt(mp_obj_is_true(flag) ? 1 : 0);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_do_not_interrupt_obj, gui_do_not_interrupt);

/* _gui.persistence_state() (degraded-review I-2, 2026-11-27): 0 persistent,
 * 1 storage OFF, 2 reboot required, 3 volatile by design. */
static mp_obj_t gui_persistence_state(void) {
    return mp_obj_new_int(nexusai_gui_persistence_state());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_persistence_state_obj, gui_persistence_state);

/* _gui.mark_live_video() (Plan D final wave fix3 m-7, 2026-11-26): a gui.py
 * video/camera widget served a frame just now -- the same `live_content`
 * Video stamp ui_engine sets, so a scheduled check-in never freezes it. */
static mp_obj_t gui_mark_live_video(void) {
    nexusai_gui_mark_live_video();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_mark_live_video_obj, gui_mark_live_video);

static mp_obj_t gui_cursor_overlay_move(size_t n_args, const mp_obj_t *args) {
    unsigned int x = (unsigned int)mp_obj_get_int(args[0]);
    unsigned int y = (unsigned int)mp_obj_get_int(args[1]);
    unsigned int scale = (n_args > 2) ? (unsigned int)mp_obj_get_int(args[2]) : 1;
    nexusai_gui_cursor_overlay_move(x, y, scale);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_cursor_overlay_move_obj, 2, 3, gui_cursor_overlay_move);

static mp_obj_t gui_cursor_overlay_reset(void) {
    nexusai_gui_cursor_overlay_reset();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_cursor_overlay_reset_obj, gui_cursor_overlay_reset);

static mp_obj_t gui_cursor_overlay_clear(void) {
    nexusai_gui_cursor_overlay_clear();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_cursor_overlay_clear_obj, gui_cursor_overlay_clear);

// ─── Animation wrappers ────────────────────────────────────────────────────────

/* _gui.anim_start(win_idx, kind, speed) -> None */
static mp_obj_t gui_anim_start(mp_obj_t win_idx_obj, mp_obj_t kind_obj, mp_obj_t speed_obj) {
    unsigned int win_idx = (unsigned int)mp_obj_get_int(win_idx_obj);
    unsigned int kind    = (unsigned int)mp_obj_get_int(kind_obj);
    unsigned int speed   = (unsigned int)mp_obj_get_int(speed_obj);
    nexusai_gui_anim_start(win_idx, kind, speed);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_3(gui_anim_start_obj, gui_anim_start);

/* _gui.anim_tick() -> int  (count of still-running animations) */
static mp_obj_t gui_anim_tick(void) {
    return mp_obj_new_int(nexusai_gui_anim_tick());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_anim_tick_obj, gui_anim_tick);

/* _gui.anim_offsets(win_idx) -> (tx, ty, alpha) */
static mp_obj_t gui_anim_offsets(mp_obj_t win_idx_obj) {
    unsigned int win_idx = (unsigned int)mp_obj_get_int(win_idx_obj);
    int tx = 0, ty = 0, alpha = 256;
    nexusai_gui_anim_offsets(win_idx, &tx, &ty, &alpha);
    mp_obj_t items[3] = { mp_obj_new_int(tx), mp_obj_new_int(ty), mp_obj_new_int(alpha) };
    return mp_obj_new_tuple(3, items);
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_anim_offsets_obj, gui_anim_offsets);

// ─── Scroll wrappers ───────────────────────────────────────────────────────────

static mp_obj_t gui_scroll_set_max(mp_obj_t view_obj, mp_obj_t max_obj) {
    nexusai_gui_scroll_set_max((unsigned int)mp_obj_get_int(view_obj),
                              (int)mp_obj_get_int(max_obj));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_scroll_set_max_obj, gui_scroll_set_max);

static mp_obj_t gui_scroll_push(mp_obj_t view_obj, mp_obj_t delta_obj) {
    nexusai_gui_scroll_push((unsigned int)mp_obj_get_int(view_obj),
                           (int)mp_obj_get_int(delta_obj));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_scroll_push_obj, gui_scroll_push);

static mp_obj_t gui_scroll_tick(void) {
    return mp_obj_new_bool(nexusai_gui_scroll_tick());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_scroll_tick_obj, gui_scroll_tick);

static mp_obj_t gui_scroll_offset(mp_obj_t view_obj) {
    return mp_obj_new_int(nexusai_gui_scroll_offset((unsigned int)mp_obj_get_int(view_obj)));
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_scroll_offset_obj, gui_scroll_offset);

// ─── Touch / Gesture wrappers ──────────────────────────────────────────────────

static mp_obj_t gui_touch_down(mp_obj_t x_obj, mp_obj_t y_obj) {
    nexusai_gui_touch_down((int)mp_obj_get_int(x_obj), (int)mp_obj_get_int(y_obj));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_touch_down_obj, gui_touch_down);

static mp_obj_t gui_touch_move(mp_obj_t x_obj, mp_obj_t y_obj) {
    nexusai_gui_touch_move((int)mp_obj_get_int(x_obj), (int)mp_obj_get_int(y_obj));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_touch_move_obj, gui_touch_move);

/* _gui.touch_up() -> int  (gesture code) */
static mp_obj_t gui_touch_up(void) {
    return mp_obj_new_int(nexusai_gui_touch_up());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_touch_up_obj, gui_touch_up);

static mp_obj_t gui_is_holding(void) {
    return mp_obj_new_bool(nexusai_gui_is_holding());
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_is_holding_obj, gui_is_holding);

/* _gui.drag_delta() -> (dx, dy) */
static mp_obj_t gui_drag_delta(void) {
    int dx = 0, dy = 0;
    nexusai_gui_drag_delta(&dx, &dy);
    mp_obj_t items[2] = { mp_obj_new_int(dx), mp_obj_new_int(dy) };
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_0(gui_drag_delta_obj, gui_drag_delta);

// ═══════════════════════════════════════════════════════════════════════════
// Medical Image Processing Module (_medimg)
// ═══════════════════════════════════════════════════════════════════════════

/* _medimg.create(width, height) -> int (image handle or -1 on error) */
static mp_obj_t medimg_create(mp_obj_t width_obj, mp_obj_t height_obj) {
    unsigned int width = mp_obj_get_int(width_obj);
    unsigned int height = mp_obj_get_int(height_obj);
    int handle = nexusai_medimg_create(width, height);
    return mp_obj_new_int(handle);
}
MP_DEFINE_CONST_FUN_OBJ_2(medimg_create_obj, medimg_create);

/* _medimg.grayscale(image_id, user_id) -> int (handle of a NEW derived image, -1 error;
   the source image is never changed: source-image integrity 2026-12-10) */
static mp_obj_t medimg_grayscale(mp_obj_t image_obj, mp_obj_t user_obj) {
    int image_id = mp_obj_get_int(image_obj);
    unsigned int user_id = mp_obj_get_int(user_obj);
    int result = nexusai_medimg_grayscale(image_id, user_id);
    return mp_obj_new_int(result);
}
MP_DEFINE_CONST_FUN_OBJ_2(medimg_grayscale_obj, medimg_grayscale);

/* _medimg.blur(image_id, user_id) -> int (handle of a NEW derived image, -1 error;
   the source image is never changed: source-image integrity 2026-12-10) */
static mp_obj_t medimg_blur(mp_obj_t image_obj, mp_obj_t user_obj) {
    int image_id = mp_obj_get_int(image_obj);
    unsigned int user_id = mp_obj_get_int(user_obj);
    int result = nexusai_medimg_blur(image_id, user_id);
    return mp_obj_new_int(result);
}
MP_DEFINE_CONST_FUN_OBJ_2(medimg_blur_obj, medimg_blur);

/* _medimg.sobel_edges(image_id, user_id) -> int (handle of a NEW derived image, -1 error;
   the source image is never changed: source-image integrity 2026-12-10) */
static mp_obj_t medimg_sobel_edges(mp_obj_t image_obj, mp_obj_t user_obj) {
    int image_id = mp_obj_get_int(image_obj);
    unsigned int user_id = mp_obj_get_int(user_obj);
    int result = nexusai_medimg_sobel_edges(image_id, user_id);
    return mp_obj_new_int(result);
}
MP_DEFINE_CONST_FUN_OBJ_2(medimg_sobel_edges_obj, medimg_sobel_edges);

/* _medimg.free(image_id) -> int (0, -1 for an unknown handle, -2 permission denied) */
static mp_obj_t medimg_free(mp_obj_t image_obj) {
    return mp_obj_new_int(nexusai_medimg_free(mp_obj_get_int(image_obj)));
}
MP_DEFINE_CONST_FUN_OBJ_1(medimg_free_obj, medimg_free);

/* _medimg.dims(image_id) -> (width, height) */
static mp_obj_t medimg_dims(mp_obj_t image_obj) {
    int image_id = mp_obj_get_int(image_obj);
    unsigned int width = 0, height = 0;
    int result = nexusai_medimg_dims(image_id, &width, &height);
    if (result == 0) {
        mp_obj_t ret[2] = { mp_obj_new_int(width), mp_obj_new_int(height) };
        return mp_obj_new_tuple(2, ret);
    }
    return MP_OBJ_NULL;
}
MP_DEFINE_CONST_FUN_OBJ_1(medimg_dims_obj, medimg_dims);

/* _medimg.encrypt(image_id, user_id) -> bytes (encrypted data) */
static mp_obj_t medimg_encrypt(mp_obj_t image_obj, mp_obj_t user_obj) {
    int image_id = mp_obj_get_int(image_obj);
    unsigned int user_id = mp_obj_get_int(user_obj);

    unsigned char *data_ptr = NULL;
    unsigned int data_len = 0;

    int result = nexusai_medimg_encrypt(image_id, user_id, &data_ptr, &data_len);
    if (result != 0 || data_ptr == NULL) {
        return mp_const_none;
    }

    /* Copy encrypted bytes into a new Python bytes object, then free the Rust buffer. */
    mp_obj_t ret = mp_obj_new_bytes(data_ptr, data_len);
    nexusai_medimg_free_buffer(data_ptr, data_len);
    return ret;
}
MP_DEFINE_CONST_FUN_OBJ_2(medimg_encrypt_obj, medimg_encrypt);

/* _medimg.decrypt(data, user_id) -> int (image handle or -1 on error) */
static mp_obj_t medimg_decrypt(mp_obj_t data_obj, mp_obj_t user_obj) {
    mp_buffer_info_t bufinfo;
    mp_get_buffer_raise(data_obj, &bufinfo, MP_BUFFER_READ);
    unsigned int user_id = mp_obj_get_int(user_obj);

    int handle = nexusai_medimg_decrypt((const unsigned char *)bufinfo.buf, bufinfo.len, user_id);
    return mp_obj_new_int(handle);
}
MP_DEFINE_CONST_FUN_OBJ_2(medimg_decrypt_obj, medimg_decrypt);

/* _medimg.hash(image_id, user_id) -> bytes (32-byte HMAC-SHA256) */
static mp_obj_t medimg_hash(mp_obj_t image_obj, mp_obj_t user_obj) {
    int image_id = mp_obj_get_int(image_obj);
    unsigned int user_id = mp_obj_get_int(user_obj);

    unsigned char hash_buf[32];
    int result = nexusai_medimg_hash(image_id, user_id, hash_buf);
    if (result != 0) {
        return mp_const_none;
    }

    return mp_obj_new_bytes(hash_buf, 32);
}
MP_DEFINE_CONST_FUN_OBJ_2(medimg_hash_obj, medimg_hash);

/* _medimg.dicom_parse(data, user_id) -> int (image handle or -1 on error) */
static mp_obj_t medimg_dicom_parse(mp_obj_t data_obj, mp_obj_t user_obj) {
    mp_buffer_info_t bufinfo;
    mp_get_buffer_raise(data_obj, &bufinfo, MP_BUFFER_READ);
    unsigned int user_id = mp_obj_get_int(user_obj);
    int handle = nexusai_medimg_dicom_parse((const unsigned char *)bufinfo.buf, bufinfo.len, user_id);
    return mp_obj_new_int(handle);
}
MP_DEFINE_CONST_FUN_OBJ_2(medimg_dicom_parse_obj, medimg_dicom_parse);


/* ── NXUI engine (2026-11-03, src/kernel/ui_engine.rs) ───────────────────
 * _gui.ui_load(src, native_draw=True) -> handle  (ValueError(message))
 * _gui.ui_poll(h) -> None | (event, id, handler)
 * _gui.ui_get(h, id) -> str | None
 * _gui.ui_set(h, id, value) -> None              (ValueError(code))
 * _gui.ui_close(h) -> None
 * _gui.ui_dirty(h) -> tuple of node indices (python renderer only)
 * _gui.ui_node(h, idx) -> (kind, id, text, x, y, w, h, value, focused, on) | None
 * Errors are raised with the message as the exception ARGUMENT: this port
 * builds with MICROPY_ERROR_REPORTING_TERSE, which drops mp_raise_msg text,
 * and the parser's `line N: code: detail` is what a script (or a repair
 * prompt) needs to see.  Strings cross through static buffers: the
 * interpreter is single-threaded and each wrapper copies them into Python
 * objects before returning. */
extern long long nexusai_ui_load(const unsigned char *src, unsigned int src_len, unsigned int native_draw,
                                 unsigned char *err, unsigned int err_cap, unsigned int *err_len);
extern int nexusai_ui_poll(unsigned int h,
                           unsigned char *kind, unsigned int kind_cap, unsigned int *kind_len,
                           unsigned char *id, unsigned int id_cap, unsigned int *id_len,
                           unsigned char *hd, unsigned int hd_cap, unsigned int *hd_len);
extern int nexusai_ui_get(unsigned int h, const unsigned char *id, unsigned int id_len,
                          unsigned char *out, unsigned int out_cap, unsigned int *out_len);
extern int nexusai_ui_set(unsigned int h, const unsigned char *id, unsigned int id_len,
                          const unsigned char *value, unsigned int value_len);
extern int nexusai_ui_set_frame(unsigned int h, const unsigned char *id, unsigned int id_len,
                                const unsigned char *data, unsigned int data_len,
                                unsigned int w, unsigned int hgt, unsigned int channels);
extern int nexusai_ui_focus(unsigned int h, const unsigned char *id, unsigned int id_len);
extern void nexusai_ui_close(unsigned int h);
extern int nexusai_ui_dirty(unsigned int h, unsigned int *out, unsigned int cap);
extern int nexusai_ui_node(unsigned int h, unsigned int idx,
                           unsigned char *kind, unsigned int kind_cap, unsigned int *kind_len,
                           unsigned char *id, unsigned int id_cap, unsigned int *id_len,
                           unsigned char *text, unsigned int text_cap, unsigned int *text_len,
                           unsigned char *value, unsigned int value_cap, unsigned int *value_len,
                           int *rect, unsigned int *flags);

static unsigned char nxui_big[4224];
static unsigned char nxui_a[96], nxui_b[96], nxui_c[96];
static unsigned int nxui_dirty_buf[128];

static NORETURN void nxui_raise(const unsigned char *msg, unsigned int len) {
    nlr_raise(mp_obj_new_exception_arg1(&mp_type_ValueError,
                                        mp_obj_new_str((const char *)msg, len)));
}

static void nxui_bad_handle(int rc) {
    if (rc == -1) {
        nxui_raise((const unsigned char *)"bad-handle", 10);
    }
    if (rc == -2) {
        nxui_raise((const unsigned char *)"not-utf8", 8);
    }
}

static mp_obj_t gui_ui_load(size_t n_args, const mp_obj_t *args) {
    size_t len;
    const char *src = mp_obj_str_get_data(args[0], &len);
    unsigned int native = (n_args > 1) ? (mp_obj_is_true(args[1]) ? 1 : 0) : 1;
    unsigned int elen = 0;
    long long h = nexusai_ui_load((const unsigned char *)src, (unsigned int)len, native,
                                  nxui_big, sizeof(nxui_big), &elen);
    if (h < 0) {
        nxui_raise(nxui_big, elen);
    }
    return mp_obj_new_int((mp_int_t)h);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_ui_load_obj, 1, 2, gui_ui_load);

static mp_obj_t gui_ui_poll(mp_obj_t h_obj) {
    unsigned int kl = 0, il = 0, hl = 0;
    int rc = nexusai_ui_poll((unsigned int)mp_obj_get_int(h_obj),
                             nxui_a, sizeof(nxui_a), &kl,
                             nxui_b, sizeof(nxui_b), &il,
                             nxui_c, sizeof(nxui_c), &hl);
    nxui_bad_handle(rc);
    if (rc == 0) {
        return mp_const_none;
    }
    mp_obj_t items[3] = {
        mp_obj_new_str((const char *)nxui_a, kl),
        mp_obj_new_str((const char *)nxui_b, il),
        mp_obj_new_str((const char *)nxui_c, hl),
    };
    return mp_obj_new_tuple(3, items);
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_ui_poll_obj, gui_ui_poll);

static mp_obj_t gui_ui_get(mp_obj_t h_obj, mp_obj_t id_obj) {
    size_t idl;
    const char *id = mp_obj_str_get_data(id_obj, &idl);
    unsigned int vl = 0;
    int rc = nexusai_ui_get((unsigned int)mp_obj_get_int(h_obj), (const unsigned char *)id,
                            (unsigned int)idl, nxui_big, sizeof(nxui_big), &vl);
    nxui_bad_handle(rc);
    if (rc == 0) {
        return mp_const_none;
    }
    return mp_obj_new_str((const char *)nxui_big, vl);
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_ui_get_obj, gui_ui_get);

static mp_obj_t gui_ui_set(mp_obj_t h_obj, mp_obj_t id_obj, mp_obj_t value_obj) {
    size_t idl, vl;
    const char *id = mp_obj_str_get_data(id_obj, &idl);
    const char *value = mp_obj_str_get_data(value_obj, &vl);
    int rc = nexusai_ui_set((unsigned int)mp_obj_get_int(h_obj), (const unsigned char *)id,
                            (unsigned int)idl, (const unsigned char *)value, (unsigned int)vl);
    nxui_bad_handle(rc);
    if (rc == 1) {
        nxui_raise((const unsigned char *)"no-such-id", 10);
    }
    if (rc == 2) {
        nxui_raise((const unsigned char *)"read-only", 9);
    }
    if (rc == 3) {
        nxui_raise((const unsigned char *)"bad-value", 9);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_3(gui_ui_set_obj, gui_ui_set);

/* _gui.ui_set_frame(h, id, data, w, h, channels) -> None   (2026-11-30)
 * Camera pixels into an NXUI `camera` widget; the kernel copies `data`
 * (bytes / bytearray / memoryview, w*h*channels long, channels 1 or 3). */
static mp_obj_t gui_ui_set_frame(size_t n_args, const mp_obj_t *args) {
    size_t idl;
    const char *id = mp_obj_str_get_data(args[1], &idl);
    mp_buffer_info_t buf;
    mp_get_buffer_raise(args[2], &buf, MP_BUFFER_READ);
    int rc = nexusai_ui_set_frame((unsigned int)mp_obj_get_int(args[0]),
                                  (const unsigned char *)id, (unsigned int)idl,
                                  (const unsigned char *)buf.buf, (unsigned int)buf.len,
                                  (unsigned int)mp_obj_get_int(args[3]),
                                  (unsigned int)mp_obj_get_int(args[4]),
                                  (unsigned int)mp_obj_get_int(args[5]));
    nxui_bad_handle(rc);
    if (rc == 1) {
        nxui_raise((const unsigned char *)"no-such-id", 10);
    }
    if (rc == 2) {
        nxui_raise((const unsigned char *)"read-only", 9);
    }
    if (rc == 3) {
        nxui_raise((const unsigned char *)"bad-value", 9);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_ui_set_frame_obj, 6, 6, gui_ui_set_frame);

static mp_obj_t gui_ui_focus(mp_obj_t h_obj, mp_obj_t id_obj) {
    size_t idl;
    const char *id = mp_obj_str_get_data(id_obj, &idl);
    int rc = nexusai_ui_focus((unsigned int)mp_obj_get_int(h_obj), (const unsigned char *)id,
                              (unsigned int)idl);
    nxui_bad_handle(rc);
    if (rc == 1) {
        nxui_raise((const unsigned char *)"no-such-id", 10);
    }
    if (rc == 2) {
        nxui_raise((const unsigned char *)"read-only", 9);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_ui_focus_obj, gui_ui_focus);

/* ── barcodes (2026-11-03): src/kernel/barcode_ffi.rs ───────────────────── */
extern int nexusai_barcode_draw(unsigned int x, unsigned int y, unsigned int w, unsigned int h,
                                const unsigned char *fmt, unsigned int fmt_len,
                                const unsigned char *data, unsigned int data_len);
extern int nexusai_barcode_matrix(const unsigned char *fmt, unsigned int fmt_len,
                                  const unsigned char *data, unsigned int data_len,
                                  unsigned char *out, unsigned int out_cap, unsigned int *dims,
                                  unsigned char *text, unsigned int text_cap,
                                  unsigned int *text_len);
extern unsigned int nexusai_barcode_error(int num, unsigned char *out, unsigned int cap);
extern int nexusai_barcode_scan(const unsigned char *frame, unsigned int len, unsigned int w,
                                unsigned int h, unsigned int bpp, unsigned char *out,
                                unsigned int cap, unsigned int *fmt_out);
extern int nexusai_ui_draw_barcode(unsigned int h, const unsigned char *id, unsigned int id_len);

/* Largest matrix: QR version 40 = 177 x 177 modules. */
static unsigned char barcode_modules[177 * 177];
static unsigned char barcode_text[64];

/* ValueError("<code>: <message>") — the message rides as the argument
 * because the build uses MICROPY_ERROR_REPORTING_TERSE. */
static NORETURN void barcode_raise(int rc) {
    unsigned char msg[96];
    unsigned int n = nexusai_barcode_error(rc, msg, sizeof(msg));
    nxui_raise(msg, n);
}

/* _gui.draw_barcode(x, y, w, h, format, data) -> None; ValueError on error */
static mp_obj_t gui_draw_barcode(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    size_t fl, dl;
    const char *f = mp_obj_str_get_data(args[4], &fl);
    const char *d = mp_obj_str_get_data(args[5], &dl);
    int rc = nexusai_barcode_draw(mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
                                  mp_obj_get_int(args[2]), mp_obj_get_int(args[3]),
                                  (const unsigned char *)f, (unsigned int)fl,
                                  (const unsigned char *)d, (unsigned int)dl);
    if (rc < 0) {
        barcode_raise(rc);
    }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_barcode_obj, 6, 6, gui_draw_barcode);

/* _gui.screenshot(path=None) -> str: PNG of the screen (2026-11-30).
 * OSError(EACCES) on the FS ACL, ENODEV with no display, EIO otherwise. */
extern int nexusai_capture_screenshot(const unsigned char *path, unsigned int path_len,
                                      unsigned char *out, unsigned int out_cap);
static mp_obj_t gui_screenshot(size_t n_args, const mp_obj_t *args) {
    size_t pl = 0;
    const char *p = "";
    if (n_args > 0 && args[0] != mp_const_none) {
        p = mp_obj_str_get_data(args[0], &pl);
    }
    unsigned char out[256];
    int rc = nexusai_capture_screenshot((const unsigned char *)p, (unsigned int)pl, out, sizeof(out));
    if (rc < 0) {
        mp_raise_OSError(-rc);
    }
    return mp_obj_new_str((const char *)out, (size_t)rc);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_screenshot_obj, 0, 1, gui_screenshot);

/* _gui.barcode_matrix(format, data) -> (width, height, quiet, text, modules) */
static mp_obj_t gui_barcode_matrix(mp_obj_t fmt_obj, mp_obj_t data_obj) {
    size_t fl, dl;
    const char *f = mp_obj_str_get_data(fmt_obj, &fl);
    const char *d = mp_obj_str_get_data(data_obj, &dl);
    unsigned int dims[3] = {0, 0, 0};
    unsigned int tl = 0;
    int rc = nexusai_barcode_matrix((const unsigned char *)f, (unsigned int)fl,
                                    (const unsigned char *)d, (unsigned int)dl,
                                    barcode_modules, sizeof(barcode_modules), dims,
                                    barcode_text, sizeof(barcode_text), &tl);
    if (rc < 0) {
        barcode_raise(rc);
    }
    mp_obj_t items[5] = {
        mp_obj_new_int(dims[0]),
        mp_obj_new_int(dims[1]),
        mp_obj_new_int(dims[2]),
        mp_obj_new_str((const char *)barcode_text, tl),
        mp_obj_new_bytes(barcode_modules, (size_t)rc),
    };
    return mp_obj_new_tuple(5, items);
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_barcode_matrix_obj, gui_barcode_matrix);

/* _gui.scan_barcode(frame, w, h[, bpp=3]) -> None | (format, text)
 * 2026-11-30: reads Code 128 / EAN-13 / UPC-A / QR from a camera frame (RGB888 by
 * default, bpp=1 for gray).  None = no code in THIS frame; ValueError = the
 * frame bytes do not match w*h*bpp. */
static mp_obj_t gui_scan_barcode(size_t n_args, const mp_obj_t *args) {
    mp_buffer_info_t buf;
    mp_get_buffer_raise(args[0], &buf, MP_BUFFER_READ);
    unsigned int bpp = n_args > 3 ? (unsigned int)mp_obj_get_int(args[3]) : 3;
    unsigned char text[96];
    unsigned int fmt = 0;
    int rc = nexusai_barcode_scan((const unsigned char *)buf.buf, (unsigned int)buf.len,
                                  (unsigned int)mp_obj_get_int(args[1]),
                                  (unsigned int)mp_obj_get_int(args[2]), bpp,
                                  text, sizeof(text), &fmt);
    if (rc < 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("frame size does not match w*h*bpp"));
    }
    if (rc == 0) {
        return mp_const_none;
    }
    const char *names[] = {"", "code128", "ean13", "upca", "qr"};
    mp_obj_t items[2] = {
        mp_obj_new_str(names[fmt > 4 ? 0 : fmt], strlen(names[fmt > 4 ? 0 : fmt])),
        mp_obj_new_str((const char *)text, (size_t)rc),
    };
    return mp_obj_new_tuple(2, items);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_scan_barcode_obj, 3, 4, gui_scan_barcode);

/* _gui.ui_draw_barcode(h, id) -> bool (False: no barcode widget with that id) */
static mp_obj_t gui_ui_draw_barcode(mp_obj_t h_obj, mp_obj_t id_obj) {
    size_t idl;
    const char *id = mp_obj_str_get_data(id_obj, &idl);
    int rc = nexusai_ui_draw_barcode((unsigned int)mp_obj_get_int(h_obj),
                                     (const unsigned char *)id, (unsigned int)idl);
    nxui_bad_handle(rc);
    return mp_obj_new_bool(rc == 1);
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_ui_draw_barcode_obj, gui_ui_draw_barcode);

/* _gui.draw_live(x, y, w, h, shapes, flags) -> bool   (2026-12-18)
 * The open camera's newest frame fitted into the box, `shapes` (the overlay
 * text form of ui.py) drawn over it.  flags: 1 = cover, 2 = mirror.
 * False: no camera open or no picture yet.  ValueError: bad shapes. */
extern int nexusai_gui_draw_live(int x, int y, int w, int h, const unsigned char *shapes,
                                 unsigned int shapes_len, unsigned int flags);
static mp_obj_t gui_draw_live(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    size_t sl;
    const char *shapes = mp_obj_str_get_data(args[4], &sl);
    int rc = nexusai_gui_draw_live(mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
                                   mp_obj_get_int(args[2]), mp_obj_get_int(args[3]),
                                   (const unsigned char *)shapes, (unsigned int)sl,
                                   (unsigned int)mp_obj_get_int(args[5]));
    if (rc < 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("bad-value"));
    }
    return mp_obj_new_bool(rc == 1);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_draw_live_obj, 6, 6, gui_draw_live);

/* _gui.live_run(x, y, w, h, shapes, flags, budget_ms, seen_x, seen_y,
 *               seen_btns) -> int   (2026-12-19)
 * The frame loop in the kernel: frames of the open camera with `shapes`
 * over them, one after another, until budget_ms passed, a key waits or a
 * mouse button changed.  Returns the frames shown (0: no picture - wait
 * another way).  ValueError: bad shapes. */
extern int nexusai_gui_live_run(int x, int y, int w, int h, const unsigned char *shapes,
                                unsigned int shapes_len, unsigned int flags,
                                unsigned int budget_ms, unsigned int seen_x,
                                unsigned int seen_y, unsigned int seen_btns);
static mp_obj_t gui_live_run(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    size_t sl;
    const char *shapes = mp_obj_str_get_data(args[4], &sl);
    int rc = nexusai_gui_live_run(mp_obj_get_int(args[0]), mp_obj_get_int(args[1]),
                                  mp_obj_get_int(args[2]), mp_obj_get_int(args[3]),
                                  (const unsigned char *)shapes, (unsigned int)sl,
                                  (unsigned int)mp_obj_get_int(args[5]),
                                  (unsigned int)mp_obj_get_int(args[6]),
                                  (unsigned int)mp_obj_get_int(args[7]),
                                  (unsigned int)mp_obj_get_int(args[8]),
                                  (unsigned int)mp_obj_get_int(args[9]));
    if (rc < 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("bad-value"));
    }
    return mp_obj_new_int(rc);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(gui_live_run_obj, 10, 10, gui_live_run);

static mp_obj_t gui_ui_close(mp_obj_t h_obj) {
    nexusai_ui_close((unsigned int)mp_obj_get_int(h_obj));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_ui_close_obj, gui_ui_close);

static mp_obj_t gui_ui_dirty(mp_obj_t h_obj) {
    int n = nexusai_ui_dirty((unsigned int)mp_obj_get_int(h_obj), nxui_dirty_buf,
                             sizeof(nxui_dirty_buf) / sizeof(nxui_dirty_buf[0]));
    nxui_bad_handle(n);
    mp_obj_t tup = mp_obj_new_tuple((size_t)n, NULL);
    mp_obj_tuple_t *t = MP_OBJ_TO_PTR(tup);
    for (int i = 0; i < n; i++) {
        t->items[i] = mp_obj_new_int((mp_int_t)nxui_dirty_buf[i]);
    }
    return tup;
}
MP_DEFINE_CONST_FUN_OBJ_1(gui_ui_dirty_obj, gui_ui_dirty);

static mp_obj_t gui_ui_node(mp_obj_t h_obj, mp_obj_t idx_obj) {
    unsigned int kl = 0, il = 0, tl = 0, vl = 0, flags = 0;
    int rect[4] = {0, 0, 0, 0};
    int rc = nexusai_ui_node((unsigned int)mp_obj_get_int(h_obj), (unsigned int)mp_obj_get_int(idx_obj),
                             nxui_a, sizeof(nxui_a), &kl,
                             nxui_b, sizeof(nxui_b), &il,
                             nxui_c, sizeof(nxui_c), &tl,
                             nxui_big, sizeof(nxui_big), &vl,
                             rect, &flags);
    nxui_bad_handle(rc);
    if (rc == 0) {
        return mp_const_none;
    }
    mp_obj_t items[10] = {
        mp_obj_new_str((const char *)nxui_a, kl),
        mp_obj_new_str((const char *)nxui_b, il),
        mp_obj_new_str((const char *)nxui_c, tl),
        mp_obj_new_int(rect[0]),
        mp_obj_new_int(rect[1]),
        mp_obj_new_int(rect[2]),
        mp_obj_new_int(rect[3]),
        mp_obj_new_str((const char *)nxui_big, vl),
        mp_obj_new_bool(flags & 1),
        mp_obj_new_bool(flags & 2),
    };
    return mp_obj_new_tuple(10, items);
}
MP_DEFINE_CONST_FUN_OBJ_2(gui_ui_node_obj, gui_ui_node);

static const mp_rom_map_elem_t gui_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),      MP_ROM_QSTR(MP_QSTR__gui)            },
    { MP_ROM_QSTR(MP_QSTR_screen_info),   MP_ROM_PTR(&gui_screen_info_obj)     },
    { MP_ROM_QSTR(MP_QSTR_display_refresh_hz), MP_ROM_PTR(&gui_display_refresh_hz_obj) },
    { MP_ROM_QSTR(MP_QSTR_begin_frame),   MP_ROM_PTR(&gui_begin_frame_obj)     },
    { MP_ROM_QSTR(MP_QSTR_end_frame),     MP_ROM_PTR(&gui_end_frame_obj)       },
    { MP_ROM_QSTR(MP_QSTR_set_background_active), MP_ROM_PTR(&gui_set_background_active_obj) },
    { MP_ROM_QSTR(MP_QSTR_scene_snapshot),     MP_ROM_PTR(&gui_scene_snapshot_obj)     },
    { MP_ROM_QSTR(MP_QSTR_scene_cache_valid),  MP_ROM_PTR(&gui_scene_cache_valid_obj)  },
    { MP_ROM_QSTR(MP_QSTR_scene_restore_rect), MP_ROM_PTR(&gui_scene_restore_rect_obj) },
    { MP_ROM_QSTR(MP_QSTR_scene_update_rect),  MP_ROM_PTR(&gui_scene_update_rect_obj)  },
    { MP_ROM_QSTR(MP_QSTR_hittest_begin),      MP_ROM_PTR(&gui_hittest_begin_obj)      },
    { MP_ROM_QSTR(MP_QSTR_hittest_add),        MP_ROM_PTR(&gui_hittest_add_obj)        },
    { MP_ROM_QSTR(MP_QSTR_hittest_query),      MP_ROM_PTR(&gui_hittest_query_obj)      },
    { MP_ROM_QSTR(MP_QSTR_widget_cache_capture), MP_ROM_PTR(&gui_widget_cache_capture_obj) },
    { MP_ROM_QSTR(MP_QSTR_widget_cache_blit),  MP_ROM_PTR(&gui_widget_cache_blit_obj)  },
    { MP_ROM_QSTR(MP_QSTR_widget_cache_hover), MP_ROM_PTR(&gui_widget_cache_hover_obj) },
    { MP_ROM_QSTR(MP_QSTR_widget_cache_clear), MP_ROM_PTR(&gui_widget_cache_clear_obj) },
    { MP_ROM_QSTR(MP_QSTR_widget_cache_update_rect), MP_ROM_PTR(&gui_widget_cache_update_rect_obj) },
    { MP_ROM_QSTR(MP_QSTR_idle_wait),          MP_ROM_PTR(&gui_idle_wait_obj)          },
    { MP_ROM_QSTR(MP_QSTR_frame_rect),         MP_ROM_PTR(&gui_frame_rect_obj)         },
    { MP_ROM_QSTR(MP_QSTR_theme_set),          MP_ROM_PTR(&gui_theme_set_obj)          },
    { MP_ROM_QSTR(MP_QSTR_draw_metric_card),   MP_ROM_PTR(&gui_draw_metric_card_obj)   },
    { MP_ROM_QSTR(MP_QSTR_draw_rows_card),     MP_ROM_PTR(&gui_draw_rows_card_obj)     },
    { MP_ROM_QSTR(MP_QSTR_draw_log_card),      MP_ROM_PTR(&gui_draw_log_card_obj)      },
    { MP_ROM_QSTR(MP_QSTR_draw_button2),       MP_ROM_PTR(&gui_draw_button2_obj)       },
    { MP_ROM_QSTR(MP_QSTR_draw_progress),      MP_ROM_PTR(&gui_draw_progress_obj)      },
    { MP_ROM_QSTR(MP_QSTR_draw_check),         MP_ROM_PTR(&gui_draw_check_obj)         },
    { MP_ROM_QSTR(MP_QSTR_fill_rect),     MP_ROM_PTR(&gui_fill_rect_obj)       },
    { MP_ROM_QSTR(MP_QSTR_clear),         MP_ROM_PTR(&gui_clear_obj)           },
    { MP_ROM_QSTR(MP_QSTR_draw_text),     MP_ROM_PTR(&gui_draw_text_obj)       },
    { MP_ROM_QSTR(MP_QSTR_text_width),    MP_ROM_PTR(&gui_text_width_obj)      },
    { MP_ROM_QSTR(MP_QSTR_draw_text_font),  MP_ROM_PTR(&gui_draw_text_font_obj)  },
    { MP_ROM_QSTR(MP_QSTR_text_width_font), MP_ROM_PTR(&gui_text_width_font_obj) },
    { MP_ROM_QSTR(MP_QSTR_fonts),           MP_ROM_PTR(&gui_fonts_obj)           },
    { MP_ROM_QSTR(MP_QSTR_draw_button),   MP_ROM_PTR(&gui_draw_button_obj)     },
    { MP_ROM_QSTR(MP_QSTR_message_box),   MP_ROM_PTR(&gui_message_box_obj)     },
    { MP_ROM_QSTR(MP_QSTR_mouse),         MP_ROM_PTR(&gui_mouse_obj)           },
    { MP_ROM_QSTR(MP_QSTR_mouse_state_word), MP_ROM_PTR(&gui_mouse_state_word_obj) },
    { MP_ROM_QSTR(MP_QSTR_draw_raised),   MP_ROM_PTR(&gui_draw_raised_obj)     },
    { MP_ROM_QSTR(MP_QSTR_draw_sunken),   MP_ROM_PTR(&gui_draw_sunken_obj)     },
    { MP_ROM_QSTR(MP_QSTR_draw_rgb),      MP_ROM_PTR(&gui_draw_rgb_obj)        },
    { MP_ROM_QSTR(MP_QSTR_fill_rounded_rect), MP_ROM_PTR(&gui_fill_rounded_rect_obj) },
    { MP_ROM_QSTR(MP_QSTR_fill_gradient_v),   MP_ROM_PTR(&gui_fill_gradient_v_obj)   },
    { MP_ROM_QSTR(MP_QSTR_draw_shadow),       MP_ROM_PTR(&gui_draw_shadow_obj)       },
    { MP_ROM_QSTR(MP_QSTR_draw_hline),        MP_ROM_PTR(&gui_draw_hline_obj)        },
    { MP_ROM_QSTR(MP_QSTR_draw_vline),        MP_ROM_PTR(&gui_draw_vline_obj)        },
    { MP_ROM_QSTR(MP_QSTR_pop_key),           MP_ROM_PTR(&gui_pop_key_obj)           },
    { MP_ROM_QSTR(MP_QSTR_keys_at_open),      MP_ROM_PTR(&gui_keys_at_open_obj)      },
    { MP_ROM_QSTR(MP_QSTR_is_key_down),       MP_ROM_PTR(&gui_is_key_down_obj)       },
    { MP_ROM_QSTR(MP_QSTR_key_char),          MP_ROM_PTR(&gui_key_char_obj)          },
    { MP_ROM_QSTR(MP_QSTR_screen_w),          MP_ROM_PTR(&gui_screen_w_obj)          },
    { MP_ROM_QSTR(MP_QSTR_screen_h),          MP_ROM_PTR(&gui_screen_h_obj)          },
    { MP_ROM_QSTR(MP_QSTR_set_display),       MP_ROM_PTR(&gui_set_display_obj)       },
    { MP_ROM_QSTR(MP_QSTR_screen_count),      MP_ROM_PTR(&gui_screen_count_obj)      },
    { MP_ROM_QSTR(MP_QSTR_set_theme),         MP_ROM_PTR(&gui_set_theme_obj)         },
    { MP_ROM_QSTR(MP_QSTR_cycle_theme),       MP_ROM_PTR(&gui_cycle_theme_obj)       },
    { MP_ROM_QSTR(MP_QSTR_theme_count),       MP_ROM_PTR(&gui_theme_count_obj)       },
    { MP_ROM_QSTR(MP_QSTR_set_custom_theme_color), MP_ROM_PTR(&gui_set_custom_theme_color_obj) },
    { MP_ROM_QSTR(MP_QSTR_get_theme_color),   MP_ROM_PTR(&gui_get_theme_color_obj)   },
    { MP_ROM_QSTR(MP_QSTR_init_custom_theme), MP_ROM_PTR(&gui_init_custom_theme_obj) },
    { MP_ROM_QSTR(MP_QSTR_apply_custom_theme), MP_ROM_PTR(&gui_apply_custom_theme_obj) },
    { MP_ROM_QSTR(MP_QSTR_deactivate_custom_theme), MP_ROM_PTR(&gui_deactivate_custom_theme_obj) },
    { MP_ROM_QSTR(MP_QSTR_add_icon),          MP_ROM_PTR(&gui_add_icon_obj)          },
    { MP_ROM_QSTR(MP_QSTR_remove_icon),       MP_ROM_PTR(&gui_remove_icon_obj)       },
    { MP_ROM_QSTR(MP_QSTR_icon_count),        MP_ROM_PTR(&gui_icon_count_obj)        },
    { MP_ROM_QSTR(MP_QSTR_add_window),        MP_ROM_PTR(&gui_add_window_obj)        },
    { MP_ROM_QSTR(MP_QSTR_close_window),      MP_ROM_PTR(&gui_close_window_obj)      },
    { MP_ROM_QSTR(MP_QSTR_move_window),       MP_ROM_PTR(&gui_move_window_obj)       },
    { MP_ROM_QSTR(MP_QSTR_resize_window),     MP_ROM_PTR(&gui_resize_window_obj)     },
    { MP_ROM_QSTR(MP_QSTR_set_window_title),  MP_ROM_PTR(&gui_set_window_title_obj)  },
    { MP_ROM_QSTR(MP_QSTR_window_count),      MP_ROM_PTR(&gui_window_count_obj)      },
    { MP_ROM_QSTR(MP_QSTR_get_window_geom),   MP_ROM_PTR(&gui_get_window_geom_obj)   },
    { MP_ROM_QSTR(MP_QSTR_mark_dirty),        MP_ROM_PTR(&gui_mark_dirty_obj)        },
    { MP_ROM_QSTR(MP_QSTR_focus_window),      MP_ROM_PTR(&gui_focus_window_obj)      },
    { MP_ROM_QSTR(MP_QSTR_active_window),     MP_ROM_PTR(&gui_active_window_obj)     },
    { MP_ROM_QSTR(MP_QSTR_get_screen_size),   MP_ROM_PTR(&gui_get_screen_size_obj)   },
    /* Responsive layout */
    { MP_ROM_QSTR(MP_QSTR_responsive_width),  MP_ROM_PTR(&gui_responsive_width_obj)  },
    { MP_ROM_QSTR(MP_QSTR_responsive_height), MP_ROM_PTR(&gui_responsive_height_obj) },
    { MP_ROM_QSTR(MP_QSTR_content_padding),   MP_ROM_PTR(&gui_content_padding_obj)   },
    { MP_ROM_QSTR(MP_QSTR_grid_layout),       MP_ROM_PTR(&gui_grid_layout_obj)       },
    { MP_ROM_QSTR(MP_QSTR_advance_frame),     MP_ROM_PTR(&gui_advance_frame_obj)     },
    { MP_ROM_QSTR(MP_QSTR_is_input_responsive), MP_ROM_PTR(&gui_is_input_responsive_obj) },
    { MP_ROM_QSTR(MP_QSTR_monotonic_us),      MP_ROM_PTR(&gui_monotonic_us_obj)      },
    { MP_ROM_QSTR(MP_QSTR_monotonic_ms),      MP_ROM_PTR(&gui_monotonic_ms_obj)      },
    { MP_ROM_QSTR(MP_QSTR_hwbar),             MP_ROM_PTR(&gui_hwbar_obj)             },
    { MP_ROM_QSTR(MP_QSTR_hwbar_off),         MP_ROM_PTR(&gui_hwbar_off_obj)         },
    { MP_ROM_QSTR(MP_QSTR_hwbar_setup),       MP_ROM_PTR(&gui_hwbar_setup_obj)       },
    { MP_ROM_QSTR(MP_QSTR_hwbar_paint),       MP_ROM_PTR(&gui_hwbar_paint_obj)       },
    { MP_ROM_QSTR(MP_QSTR_record_user_action), MP_ROM_PTR(&gui_record_user_action_obj) },
    { MP_ROM_QSTR(MP_QSTR_do_not_interrupt), MP_ROM_PTR(&gui_do_not_interrupt_obj) },
    { MP_ROM_QSTR(MP_QSTR_persistence_state), MP_ROM_PTR(&gui_persistence_state_obj) },
    { MP_ROM_QSTR(MP_QSTR_mark_live_video), MP_ROM_PTR(&gui_mark_live_video_obj) },
    { MP_ROM_QSTR(MP_QSTR_cursor_overlay_move), MP_ROM_PTR(&gui_cursor_overlay_move_obj) },
    { MP_ROM_QSTR(MP_QSTR_cursor_overlay_reset), MP_ROM_PTR(&gui_cursor_overlay_reset_obj) },
    { MP_ROM_QSTR(MP_QSTR_cursor_overlay_clear), MP_ROM_PTR(&gui_cursor_overlay_clear_obj) },
    /* Animation */
    { MP_ROM_QSTR(MP_QSTR_anim_start),        MP_ROM_PTR(&gui_anim_start_obj)        },
    { MP_ROM_QSTR(MP_QSTR_anim_tick),         MP_ROM_PTR(&gui_anim_tick_obj)         },
    { MP_ROM_QSTR(MP_QSTR_anim_offsets),      MP_ROM_PTR(&gui_anim_offsets_obj)      },
    /* Scroll */
    { MP_ROM_QSTR(MP_QSTR_scroll_set_max),    MP_ROM_PTR(&gui_scroll_set_max_obj)    },
    { MP_ROM_QSTR(MP_QSTR_scroll_push),       MP_ROM_PTR(&gui_scroll_push_obj)       },
    { MP_ROM_QSTR(MP_QSTR_scroll_tick),       MP_ROM_PTR(&gui_scroll_tick_obj)       },
    { MP_ROM_QSTR(MP_QSTR_scroll_offset),     MP_ROM_PTR(&gui_scroll_offset_obj)     },
    /* Touch / Gesture */
    { MP_ROM_QSTR(MP_QSTR_touch_down),        MP_ROM_PTR(&gui_touch_down_obj)        },
    { MP_ROM_QSTR(MP_QSTR_touch_move),        MP_ROM_PTR(&gui_touch_move_obj)        },
    { MP_ROM_QSTR(MP_QSTR_touch_up),          MP_ROM_PTR(&gui_touch_up_obj)          },
    { MP_ROM_QSTR(MP_QSTR_is_holding),        MP_ROM_PTR(&gui_is_holding_obj)        },
    { MP_ROM_QSTR(MP_QSTR_drag_delta),        MP_ROM_PTR(&gui_drag_delta_obj)        },
    { MP_ROM_QSTR(MP_QSTR_ui_load),           MP_ROM_PTR(&gui_ui_load_obj)           },
    { MP_ROM_QSTR(MP_QSTR_ui_poll),           MP_ROM_PTR(&gui_ui_poll_obj)           },
    { MP_ROM_QSTR(MP_QSTR_ui_get),            MP_ROM_PTR(&gui_ui_get_obj)            },
    { MP_ROM_QSTR(MP_QSTR_ui_set),            MP_ROM_PTR(&gui_ui_set_obj)            },
    { MP_ROM_QSTR(MP_QSTR_ui_set_frame),      MP_ROM_PTR(&gui_ui_set_frame_obj)      },
    { MP_ROM_QSTR(MP_QSTR_ui_draw_barcode),   MP_ROM_PTR(&gui_ui_draw_barcode_obj)   },
    { MP_ROM_QSTR(MP_QSTR_draw_barcode),      MP_ROM_PTR(&gui_draw_barcode_obj)      },
    { MP_ROM_QSTR(MP_QSTR_draw_live),         MP_ROM_PTR(&gui_draw_live_obj)         },
    { MP_ROM_QSTR(MP_QSTR_live_run),          MP_ROM_PTR(&gui_live_run_obj)          },
    { MP_ROM_QSTR(MP_QSTR_screenshot),        MP_ROM_PTR(&gui_screenshot_obj)        },
    { MP_ROM_QSTR(MP_QSTR_barcode_matrix),    MP_ROM_PTR(&gui_barcode_matrix_obj)    },
    { MP_ROM_QSTR(MP_QSTR_scan_barcode),      MP_ROM_PTR(&gui_scan_barcode_obj)      },
    { MP_ROM_QSTR(MP_QSTR_ui_focus),          MP_ROM_PTR(&gui_ui_focus_obj)          },
    { MP_ROM_QSTR(MP_QSTR_ui_close),          MP_ROM_PTR(&gui_ui_close_obj)          },
    { MP_ROM_QSTR(MP_QSTR_ui_dirty),          MP_ROM_PTR(&gui_ui_dirty_obj)          },
    { MP_ROM_QSTR(MP_QSTR_ui_node),           MP_ROM_PTR(&gui_ui_node_obj)           },
};
MP_DEFINE_CONST_DICT(gui_module_globals, gui_module_globals_table);

const mp_obj_module_t mp_module_gui = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&gui_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__gui, mp_module_gui);

/* ─── _machine module (2026-11-04): src/kernel/hw_bus_ffi.rs ─────────────
 * Natives under micropython_port/machine.py (machine.I2C / machine.SPI).
 * Every Rust entry returns >= 0 on success or -errno; we raise OSError(errno)
 * with the stock value.  Buffers go through the buffer protocol so bytes,
 * bytearray, array and memoryview slices all work; read targets must be
 * writable (MP_BUFFER_WRITE -> TypeError for bytes).  The kernel enforces the
 * sandbox capability, the agent autonomy tier and the bus policy, and audits
 * each open; nothing here is a security check. */
extern int nexusai_hw_i2c_open(const unsigned char *name, unsigned int name_len, unsigned int freq);
extern int nexusai_hw_i2c_scan(int h, unsigned int freq, unsigned char *out, unsigned int out_cap);
extern int nexusai_hw_i2c_xfer(int h, unsigned int freq, unsigned int addr, const unsigned char *wr,
                               unsigned int wr_len, unsigned char *rd, unsigned int rd_len);
extern int nexusai_hw_spi_open(const unsigned char *name, unsigned int name_len, unsigned int baud,
                               unsigned int mode, unsigned int cs);
extern int nexusai_hw_spi_xfer(int h, unsigned int baud, unsigned int mode, unsigned int cs,
                               const unsigned char *tx, unsigned char *rx, unsigned int len,
                               unsigned int fill);

/* Settings (freq / baud / mode / cs) travel with EVERY call (2026-11-04 fix
 * round 1): two machine objects on one bus never share them.  Negative
 * values are refused here; the kernel range-checks the rest. */
static unsigned int machine_uint(mp_obj_t o) {
    mp_int_t v = mp_obj_get_int(o);
    if (v < 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("negative"));
    }
    return (unsigned int)v;
}

static int machine_check(int rc) {
    if (rc < 0) {
        mp_raise_OSError(-rc);
    }
    return rc;
}

/* _machine.i2c_open(name, freq) -> handle */
static mp_obj_t machine_i2c_open(mp_obj_t name_obj, mp_obj_t freq_obj) {
    size_t nl;
    const char *n = mp_obj_str_get_data(name_obj, &nl);
    mp_int_t freq = mp_obj_get_int(freq_obj);
    if (freq <= 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("freq"));
    }
    return MP_OBJ_NEW_SMALL_INT(machine_check(
        nexusai_hw_i2c_open((const unsigned char *)n, (unsigned int)nl, (unsigned int)freq)));
}
MP_DEFINE_CONST_FUN_OBJ_2(machine_i2c_open_obj, machine_i2c_open);

/* _machine.i2c_scan(h, freq) -> bytes of ACKing 7-bit addresses */
static mp_obj_t machine_i2c_scan(mp_obj_t h_obj, mp_obj_t freq_obj) {
    unsigned char found[0x78];
    int n = machine_check(nexusai_hw_i2c_scan((int)mp_obj_get_int(h_obj), machine_uint(freq_obj),
                                              found, sizeof(found)));
    return mp_obj_new_bytes(found, (size_t)n);
}
MP_DEFINE_CONST_FUN_OBJ_2(machine_i2c_scan_obj, machine_i2c_scan);

/* _machine.i2c_xfer(h, freq, addr, wr|None, rd|None) -> None (rd filled in place) */
static mp_obj_t machine_i2c_xfer(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    mp_buffer_info_t wr = { .buf = NULL, .len = 0 };
    mp_buffer_info_t rd = { .buf = NULL, .len = 0 };
    if (args[3] != mp_const_none) {
        mp_get_buffer_raise(args[3], &wr, MP_BUFFER_READ);
    }
    if (args[4] != mp_const_none) {
        mp_get_buffer_raise(args[4], &rd, MP_BUFFER_WRITE);
    }
    mp_int_t addr = mp_obj_get_int(args[2]);
    if (addr < 0 || addr > 0x7F) {
        mp_raise_ValueError(MP_ERROR_TEXT("addr"));
    }
    machine_check(nexusai_hw_i2c_xfer((int)mp_obj_get_int(args[0]), machine_uint(args[1]),
                                      (unsigned int)addr, (const unsigned char *)wr.buf,
                                      (unsigned int)wr.len, (unsigned char *)rd.buf,
                                      (unsigned int)rd.len));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(machine_i2c_xfer_obj, 5, 5, machine_i2c_xfer);

/* _machine.spi_open(name, baud, mode, cs) -> handle */
static mp_obj_t machine_spi_open(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    size_t nl;
    const char *n = mp_obj_str_get_data(args[0], &nl);
    mp_int_t baud = mp_obj_get_int(args[1]);
    mp_int_t mode = mp_obj_get_int(args[2]);
    mp_int_t cs = mp_obj_get_int(args[3]);
    if (baud <= 0 || mode < 0 || mode > 3 || cs < 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("spi args"));
    }
    return MP_OBJ_NEW_SMALL_INT(machine_check(nexusai_hw_spi_open(
        (const unsigned char *)n, (unsigned int)nl, (unsigned int)baud, (unsigned int)mode,
        (unsigned int)cs)));
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(machine_spi_open_obj, 4, 4, machine_spi_open);

/* _machine.spi_xfer(h, baud, mode, cs, tx|None, rx|None, n, fill) -> None.
 * tx None -> every frame sends `fill`; rx None -> read data discarded; given
 * buffers must be exactly n bytes. */
static mp_obj_t machine_spi_xfer(size_t n_args, const mp_obj_t *args) {
    (void)n_args;
    mp_buffer_info_t tx = { .buf = NULL, .len = 0 };
    mp_buffer_info_t rx = { .buf = NULL, .len = 0 };
    mp_int_t n = mp_obj_get_int(args[6]);
    if (n < 0) {
        mp_raise_ValueError(MP_ERROR_TEXT("len"));
    }
    if (args[4] != mp_const_none) {
        mp_get_buffer_raise(args[4], &tx, MP_BUFFER_READ);
        if ((mp_int_t)tx.len != n) {
            mp_raise_ValueError(MP_ERROR_TEXT("len"));
        }
    }
    if (args[5] != mp_const_none) {
        mp_get_buffer_raise(args[5], &rx, MP_BUFFER_WRITE);
        if ((mp_int_t)rx.len != n) {
            mp_raise_ValueError(MP_ERROR_TEXT("len"));
        }
    }
    machine_check(nexusai_hw_spi_xfer((int)mp_obj_get_int(args[0]), machine_uint(args[1]),
                                      machine_uint(args[2]), machine_uint(args[3]),
                                      (const unsigned char *)tx.buf, (unsigned char *)rx.buf,
                                      (unsigned int)n,
                                      (unsigned int)(mp_obj_get_int(args[7]) & 0xFF)));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(machine_spi_xfer_obj, 8, 8, machine_spi_xfer);

static const mp_rom_map_elem_t machine_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__machine)        },
    { MP_ROM_QSTR(MP_QSTR_i2c_open), MP_ROM_PTR(&machine_i2c_open_obj)    },
    { MP_ROM_QSTR(MP_QSTR_i2c_scan), MP_ROM_PTR(&machine_i2c_scan_obj)    },
    { MP_ROM_QSTR(MP_QSTR_i2c_xfer), MP_ROM_PTR(&machine_i2c_xfer_obj)    },
    { MP_ROM_QSTR(MP_QSTR_spi_open), MP_ROM_PTR(&machine_spi_open_obj)    },
    { MP_ROM_QSTR(MP_QSTR_spi_xfer), MP_ROM_PTR(&machine_spi_xfer_obj)    },
};
MP_DEFINE_CONST_DICT(machine_module_globals, machine_module_globals_table);

const mp_obj_module_t mp_module__machine = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&machine_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__machine, mp_module__machine);

/* ─── _firewall module ─────────────────────────────────────────────────── */
static mp_obj_t fw_is_enabled(void) { return mp_obj_new_bool(nexusai_fw_is_enabled()); }
MP_DEFINE_CONST_FUN_OBJ_0(fw_is_enabled_obj, fw_is_enabled);

static mp_obj_t fw_default_policy(void) { return mp_obj_new_int(nexusai_fw_default_policy()); }
MP_DEFINE_CONST_FUN_OBJ_0(fw_default_policy_obj, fw_default_policy);

static mp_obj_t fw_rule_count(void) { return mp_obj_new_int(nexusai_fw_rule_count()); }
MP_DEFINE_CONST_FUN_OBJ_0(fw_rule_count_obj, fw_rule_count);

static mp_obj_t fw_add_rule(size_t n_args, const mp_obj_t *args) {
    size_t al, pl, sl, dl, ql, cl;
    const char *a = mp_obj_str_get_data(args[0], &al);
    const char *p = mp_obj_str_get_data(args[1], &pl);
    const char *s = mp_obj_str_get_data(args[2], &sl);
    const char *d = mp_obj_str_get_data(args[3], &dl);
    const char *q = mp_obj_str_get_data(args[4], &ql);
    const char *c = "";
    cl = 0;
    if (n_args > 5) { c = mp_obj_str_get_data(args[5], &cl); }
    int r = nexusai_fw_add_rule((const unsigned char *)a, al,
                                (const unsigned char *)p, pl,
                                (const unsigned char *)s, sl,
                                (const unsigned char *)d, dl,
                                (const unsigned char *)q, ql,
                                (const unsigned char *)c, cl);
    if (r < 0) { mp_raise_ValueError(MP_ERROR_TEXT("firewall add_rule rejected")); }
    return mp_obj_new_int(r);
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(fw_add_rule_obj, 5, 6, fw_add_rule);

static mp_obj_t fw_remove_rule(mp_obj_t id_obj) {
    int r = nexusai_fw_remove_rule(mp_obj_get_int(id_obj));
    if (r != 0) { mp_raise_ValueError(MP_ERROR_TEXT("firewall remove_rule failed")); }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(fw_remove_rule_obj, fw_remove_rule);

static mp_obj_t fw_enable_rule(mp_obj_t id_obj, mp_obj_t on_obj) {
    int r = nexusai_fw_enable_rule(mp_obj_get_int(id_obj), mp_obj_is_true(on_obj) ? 1 : 0);
    if (r != 0) { mp_raise_ValueError(MP_ERROR_TEXT("firewall enable_rule failed")); }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_2(fw_enable_rule_obj, fw_enable_rule);

static mp_obj_t fw_set_enabled(mp_obj_t on_obj) {
    int r = nexusai_fw_set_enabled(mp_obj_is_true(on_obj) ? 1 : 0);
    if (r != 0) { mp_raise_ValueError(MP_ERROR_TEXT("firewall set_enabled denied")); }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(fw_set_enabled_obj, fw_set_enabled);

static mp_obj_t fw_set_default_drop(mp_obj_t drop_obj) {
    int r = nexusai_fw_set_default_drop(mp_obj_is_true(drop_obj) ? 1 : 0);
    if (r != 0) { mp_raise_ValueError(MP_ERROR_TEXT("firewall set_default_drop denied")); }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(fw_set_default_drop_obj, fw_set_default_drop);

static mp_obj_t fw_flush(void) {
    int r = nexusai_fw_flush();
    if (r != 0) { mp_raise_ValueError(MP_ERROR_TEXT("firewall flush denied")); }
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(fw_flush_obj, fw_flush);

static const mp_rom_map_elem_t firewall_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),         MP_ROM_QSTR(MP_QSTR__firewall)        },
    { MP_ROM_QSTR(MP_QSTR_is_enabled),       MP_ROM_PTR(&fw_is_enabled_obj)        },
    { MP_ROM_QSTR(MP_QSTR_default_policy),   MP_ROM_PTR(&fw_default_policy_obj)    },
    { MP_ROM_QSTR(MP_QSTR_rule_count),       MP_ROM_PTR(&fw_rule_count_obj)        },
    { MP_ROM_QSTR(MP_QSTR_add_rule),         MP_ROM_PTR(&fw_add_rule_obj)          },
    { MP_ROM_QSTR(MP_QSTR_remove_rule),      MP_ROM_PTR(&fw_remove_rule_obj)       },
    { MP_ROM_QSTR(MP_QSTR_enable_rule),      MP_ROM_PTR(&fw_enable_rule_obj)       },
    { MP_ROM_QSTR(MP_QSTR_set_enabled),      MP_ROM_PTR(&fw_set_enabled_obj)       },
    { MP_ROM_QSTR(MP_QSTR_set_default_drop), MP_ROM_PTR(&fw_set_default_drop_obj)  },
    { MP_ROM_QSTR(MP_QSTR_flush),            MP_ROM_PTR(&fw_flush_obj)             },
};
MP_DEFINE_CONST_DICT(firewall_module_globals, firewall_module_globals_table);

const mp_obj_module_t mp_module_firewall = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&firewall_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__firewall, mp_module_firewall);

// ─── Medical Image Module Registration ──────────────────────────────────────
static const mp_rom_map_elem_t medimg_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),    MP_ROM_QSTR(MP_QSTR__medimg)       },
    { MP_ROM_QSTR(MP_QSTR_create),      MP_ROM_PTR(&medimg_create_obj)     },
    { MP_ROM_QSTR(MP_QSTR_grayscale),   MP_ROM_PTR(&medimg_grayscale_obj)  },
    { MP_ROM_QSTR(MP_QSTR_blur),        MP_ROM_PTR(&medimg_blur_obj)       },
    { MP_ROM_QSTR(MP_QSTR_sobel_edges), MP_ROM_PTR(&medimg_sobel_edges_obj) },
    { MP_ROM_QSTR(MP_QSTR_encrypt),     MP_ROM_PTR(&medimg_encrypt_obj)    },
    { MP_ROM_QSTR(MP_QSTR_decrypt),     MP_ROM_PTR(&medimg_decrypt_obj)    },
    { MP_ROM_QSTR(MP_QSTR_hash),        MP_ROM_PTR(&medimg_hash_obj)       },
    { MP_ROM_QSTR(MP_QSTR_dims),        MP_ROM_PTR(&medimg_dims_obj)       },
    { MP_ROM_QSTR(MP_QSTR_free),        MP_ROM_PTR(&medimg_free_obj)       },
    { MP_ROM_QSTR(MP_QSTR_dicom_parse), MP_ROM_PTR(&medimg_dicom_parse_obj) },
};
MP_DEFINE_CONST_DICT(medimg_module_globals, medimg_module_globals_table);

const mp_obj_module_t mp_module_medimg = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&medimg_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__medimg, mp_module_medimg);

// ─── _fhir native module ─────────────────────────────────────────────────────

extern int  nexusai_fhir_build_observation(
    const unsigned char *id_ptr,          unsigned int id_len,
    const unsigned char *patient_ref_ptr, unsigned int patient_ref_len,
    const unsigned char *code_ptr,        unsigned int code_len,
    const unsigned char *code_sys_ptr,    unsigned int code_sys_len,
    const unsigned char *display_ptr,     unsigned int display_len,
    const unsigned char *value_ptr,       unsigned int value_len,
    const unsigned char *unit_ptr,        unsigned int unit_len,
    const unsigned char *unit_code_ptr,   unsigned int unit_code_len,
    const unsigned char *status_ptr,      unsigned int status_len,
    unsigned char **out_ptr, unsigned int *out_len);

extern int  nexusai_fhir_build_bundle_raw(
    const unsigned char *id_ptr, unsigned int id_len,
    const unsigned char * const *entries_ptrs, const unsigned int *entries_lens,
    unsigned int entry_count,
    unsigned char **out_ptr, unsigned int *out_len);

extern void nexusai_fhir_free_buffer(unsigned char *ptr, unsigned int len);

extern int  nexusai_hl7_build_oru_r01(
    const unsigned char *sending_app_ptr,  unsigned int sending_app_len,
    const unsigned char *sending_fac_ptr,  unsigned int sending_fac_len,
    const unsigned char *recv_app_ptr,     unsigned int recv_app_len,
    const unsigned char *recv_fac_ptr,     unsigned int recv_fac_len,
    const unsigned char *msg_id_ptr,       unsigned int msg_id_len,
    const unsigned char *patient_id_ptr,   unsigned int patient_id_len,
    const unsigned char *last_ptr,         unsigned int last_len,
    const unsigned char *first_ptr,        unsigned int first_len,
    const unsigned char *dob_ptr,          unsigned int dob_len,
    const unsigned char *placer_id_ptr,    unsigned int placer_id_len,
    const unsigned char *obs_id_ptr,       unsigned int obs_id_len,
    const unsigned char *obs_nm_ptr,       unsigned int obs_nm_len,
    const unsigned char * const *vtypes_ptrs, const unsigned int *vtypes_lens,
    const unsigned char * const *lcodes_ptrs, const unsigned int *lcodes_lens,
    const unsigned char * const *lnames_ptrs, const unsigned int *lnames_lens,
    const unsigned char * const *values_ptrs, const unsigned int *values_lens,
    const unsigned char * const *units_ptrs,  const unsigned int *units_lens,
    unsigned int obs_count,
    unsigned char **out_ptr, unsigned int *out_len);

// build_observation(id, patient_ref, code, code_system, display, value, unit, unit_code, status)
// → bytes
static mp_obj_t fhir_build_observation(size_t n_args, const mp_obj_t *args) {
    (void)n_args; // always 9
    mp_buffer_info_t b[9];
    for (int i = 0; i < 9; i++) {
        mp_get_buffer_raise(args[i], &b[i], MP_BUFFER_READ);
    }
    unsigned char *out_ptr = NULL;
    unsigned int  out_len  = 0;
    int rc = nexusai_fhir_build_observation(
        b[0].buf, b[0].len,  // id
        b[1].buf, b[1].len,  // patient_ref
        b[2].buf, b[2].len,  // code
        b[3].buf, b[3].len,  // code_system
        b[4].buf, b[4].len,  // display
        b[5].buf, b[5].len,  // value
        b[6].buf, b[6].len,  // unit
        b[7].buf, b[7].len,  // unit_code
        b[8].buf, b[8].len,  // status
        &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(fhir_build_observation_obj, 9, 9, fhir_build_observation);

// build_bundle(id: bytes, entries: list[bytes]) → bytes
static mp_obj_t fhir_build_bundle(mp_obj_t id_obj, mp_obj_t entries_obj) {
    mp_buffer_info_t bid;
    mp_get_buffer_raise(id_obj, &bid, MP_BUFFER_READ);

    mp_obj_t *items;
    size_t    count;
    mp_obj_get_array(entries_obj, &count, &items);

#define FHIR_MAX_ENTRIES 32
    if (count > FHIR_MAX_ENTRIES) count = FHIR_MAX_ENTRIES;

    const unsigned char *eptrs[FHIR_MAX_ENTRIES];
    unsigned int         elens[FHIR_MAX_ENTRIES];
    mp_buffer_info_t     ebufs[FHIR_MAX_ENTRIES];
    for (size_t i = 0; i < count; i++) {
        mp_get_buffer_raise(items[i], &ebufs[i], MP_BUFFER_READ);
        eptrs[i] = ebufs[i].buf;
        elens[i] = (unsigned int)ebufs[i].len;
    }

    unsigned char *out_ptr = NULL;
    unsigned int   out_len = 0;
    int rc = nexusai_fhir_build_bundle_raw(
        bid.buf, (unsigned int)bid.len,
        eptrs, elens, (unsigned int)count,
        &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_2(fhir_build_bundle_obj, fhir_build_bundle);

static const mp_rom_map_elem_t fhir_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),         MP_ROM_QSTR(MP_QSTR__fhir)             },
    { MP_ROM_QSTR(MP_QSTR_build_observation), MP_ROM_PTR(&fhir_build_observation_obj) },
    { MP_ROM_QSTR(MP_QSTR_build_bundle),      MP_ROM_PTR(&fhir_build_bundle_obj)      },
};
MP_DEFINE_CONST_DICT(fhir_module_globals, fhir_module_globals_table);

const mp_obj_module_t mp_module_fhir = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&fhir_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__fhir, mp_module_fhir);

// ─── _hl7 native module ──────────────────────────────────────────────────────

// build_oru_r01(sending_app, sending_fac, recv_app, recv_fac, msg_id,
//               patient_id, last, first, dob,
//               placer_id, obs_id, obs_nm,
//               obs_list) → bytes
// obs_list: list of (value_type, loinc_code, loinc_name, value, units) tuples/lists
static mp_obj_t hl7_build_oru_r01(size_t n_args, const mp_obj_t *args) {
    (void)n_args; // always 13
    mp_buffer_info_t b[12];
    for (int i = 0; i < 12; i++) {
        mp_get_buffer_raise(args[i], &b[i], MP_BUFFER_READ);
    }

    mp_obj_t *obs_items;
    size_t    obs_count;
    mp_obj_get_array(args[12], &obs_count, &obs_items);

#define HL7_MAX_OBX 16
    if (obs_count > HL7_MAX_OBX) obs_count = HL7_MAX_OBX;

    const unsigned char *vtypes_p[HL7_MAX_OBX], *lcodes_p[HL7_MAX_OBX];
    const unsigned char *lnames_p[HL7_MAX_OBX], *values_p[HL7_MAX_OBX];
    const unsigned char *units_p [HL7_MAX_OBX];
    unsigned int vtypes_l[HL7_MAX_OBX], lcodes_l[HL7_MAX_OBX];
    unsigned int lnames_l[HL7_MAX_OBX], values_l[HL7_MAX_OBX], units_l[HL7_MAX_OBX];
    mp_buffer_info_t obx_b[HL7_MAX_OBX][5];

    for (size_t i = 0; i < obs_count; i++) {
        mp_obj_t *tup; size_t tlen;
        mp_obj_get_array(obs_items[i], &tlen, &tup);
        if (tlen < 5) { obs_count = i; break; }
        for (int j = 0; j < 5; j++) mp_get_buffer_raise(tup[j], &obx_b[i][j], MP_BUFFER_READ);
        vtypes_p[i] = obx_b[i][0].buf; vtypes_l[i] = obx_b[i][0].len;
        lcodes_p[i] = obx_b[i][1].buf; lcodes_l[i] = obx_b[i][1].len;
        lnames_p[i] = obx_b[i][2].buf; lnames_l[i] = obx_b[i][2].len;
        values_p[i] = obx_b[i][3].buf; values_l[i] = obx_b[i][3].len;
        units_p [i] = obx_b[i][4].buf; units_l [i] = obx_b[i][4].len;
    }

    unsigned char *out_ptr = NULL;
    unsigned int   out_len = 0;
    int rc = nexusai_hl7_build_oru_r01(
        b[0].buf, b[0].len,   // sending_app
        b[1].buf, b[1].len,   // sending_fac
        b[2].buf, b[2].len,   // recv_app
        b[3].buf, b[3].len,   // recv_fac
        b[4].buf, b[4].len,   // msg_id
        b[5].buf, b[5].len,   // patient_id
        b[6].buf, b[6].len,   // last
        b[7].buf, b[7].len,   // first
        b[8].buf, b[8].len,   // dob
        b[9].buf, b[9].len,   // placer_id
        b[10].buf, b[10].len, // obs_id
        b[11].buf, b[11].len, // obs_nm
        vtypes_p, vtypes_l,
        lcodes_p, lcodes_l,
        lnames_p, lnames_l,
        values_p, values_l,
        units_p,  units_l,
        (unsigned int)obs_count,
        &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(hl7_build_oru_r01_obj, 13, 13, hl7_build_oru_r01);

static const mp_rom_map_elem_t hl7_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),       MP_ROM_QSTR(MP_QSTR__hl7)             },
    { MP_ROM_QSTR(MP_QSTR_build_oru_r01),  MP_ROM_PTR(&hl7_build_oru_r01_obj)   },
};
MP_DEFINE_CONST_DICT(hl7_module_globals, hl7_module_globals_table);

const mp_obj_module_t mp_module_hl7 = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&hl7_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__hl7, mp_module_hl7);

// ─── _mllp native module ───────────────────────────────────────────────────

extern int nexusai_mllp_wrap(
    const unsigned char *payload_ptr,
    unsigned int payload_len,
    unsigned char **out_ptr,
    unsigned int *out_len);
extern int nexusai_mllp_build_ack(
    const unsigned char *sending_app_ptr, unsigned int sending_app_len,
    const unsigned char *sending_fac_ptr, unsigned int sending_fac_len,
    const unsigned char *receiving_app_ptr, unsigned int receiving_app_len,
    const unsigned char *recv_fac_ptr, unsigned int recv_fac_len,
    const unsigned char *msg_id_ptr, unsigned int msg_id_len,
    const unsigned char *orig_id_ptr, unsigned int orig_id_len,
    unsigned int ack_code,
    const unsigned char *text_ptr, unsigned int text_len,
    unsigned char **out_ptr, unsigned int *out_len);

static mp_obj_t mllp_wrap(mp_obj_t payload_obj) {
    mp_buffer_info_t payload;
    mp_get_buffer_raise(payload_obj, &payload, MP_BUFFER_READ);
    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_mllp_wrap(payload.buf, (unsigned int)payload.len, &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_1(mllp_wrap_obj, mllp_wrap);

static mp_obj_t mllp_build_ack(size_t n_args, const mp_obj_t *args) {
    mp_buffer_info_t b[7];
    for (int i = 0; i < 6; i++) {
        mp_get_buffer_raise(args[i], &b[i], MP_BUFFER_READ);
    }
    unsigned int ack_code = (unsigned int)mp_obj_get_int(args[6]);
    mp_buffer_info_t text;
    mp_get_buffer_raise(args[7], &text, MP_BUFFER_READ);
    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_mllp_build_ack(
        b[0].buf, b[0].len,
        b[1].buf, b[1].len,
        b[2].buf, b[2].len,
        b[3].buf, b[3].len,
        b[4].buf, b[4].len,
        b[5].buf, b[5].len,
        ack_code,
        text.buf, text.len,
        &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(mllp_build_ack_obj, 8, 8, mllp_build_ack);

static const mp_rom_map_elem_t mllp_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__mllp) },
    { MP_ROM_QSTR(MP_QSTR_wrap), MP_ROM_PTR(&mllp_wrap_obj) },
    { MP_ROM_QSTR(MP_QSTR_build_ack), MP_ROM_PTR(&mllp_build_ack_obj) },
};
MP_DEFINE_CONST_DICT(mllp_module_globals, mllp_module_globals_table);

const mp_obj_module_t mp_module_mllp = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&mllp_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__mllp, mp_module_mllp);

// ─── _medchan native module (2026-12-06) ───────────────────────────────────
//
// Message channels on the kernel's medical listeners.  The kernel owns the
// connection (listener, mutual TLS, framing, protocol replies); these thunks
// only move whole messages.  Every access rule lives in the kernel
// (`med_chan_svc`): the thunks pass a listener kind and raise the errno the
// kernel returns.  kind: 0 MLLP, 1 IEEE 11073, 2 DICOM.

extern int nexusai_medchan_open(unsigned int kind);
extern void nexusai_medchan_close(unsigned int kind);
extern int nexusai_medchan_peek_len(unsigned int kind, unsigned int *len);
extern int nexusai_medchan_recv_into(unsigned int kind, unsigned char *buf,
    unsigned int cap, unsigned int *out_len, unsigned long long *conn,
    unsigned char *peer);
extern int nexusai_medchan_send(unsigned int kind, unsigned long long conn,
    const unsigned char *ptr, unsigned int len);
extern int nexusai_medchan_peers(unsigned int kind, unsigned long long *conns,
    unsigned char *peers, unsigned int max);
extern int nexusai_medchan_status(unsigned int kind, unsigned int *dropped,
    unsigned int *pending);

#define MEDCHAN_PEER_LEN 32
#define MEDCHAN_MAX_PEERS 8

static mp_obj_t medchan_open(mp_obj_t kind_obj) {
    int rc = nexusai_medchan_open((unsigned int)mp_obj_get_int(kind_obj));
    if (rc != 0) mp_raise_OSError(-rc);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(medchan_open_obj, medchan_open);

static mp_obj_t medchan_close(mp_obj_t kind_obj) {
    nexusai_medchan_close((unsigned int)mp_obj_get_int(kind_obj));
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_1(medchan_close_obj, medchan_close);

// recv(kind) -> None | (data: bytes, conn: int, peer: bytes[32])
//
// Order matters (security review 2026-12-06): the script's buffer is
// allocated BEFORE the kernel hands the message over, so a MemoryError here
// neither loses a message nor lets its MLLP "accepted" go out for a message
// the script never got.  The kernel's own copy never crosses the FFI (it is
// zeroed inside nexusai_medchan_recv_into).  The few small objects built
// after the hand-over sit under an nlr guard that wipes the payload if one
// of them cannot be allocated.
static mp_obj_t medchan_recv(mp_obj_t kind_obj) {
    unsigned int kind = (unsigned int)mp_obj_get_int(kind_obj);
    unsigned int want = 0;
    int rc = nexusai_medchan_peek_len(kind, &want);
    if (rc < 0) mp_raise_OSError(-rc);
    if (rc == 0) return mp_const_none;

    vstr_t vstr;
    vstr_init_len(&vstr, want);          // may raise: nothing taken yet
    unsigned int got = 0;
    unsigned long long conn = 0;
    unsigned char peer[MEDCHAN_PEER_LEN];
    rc = nexusai_medchan_recv_into(kind, (unsigned char *)vstr.buf, want,
        &got, &conn, peer);
    if (rc <= 0) {
        vstr_clear(&vstr);
        if (rc < 0 && rc != -MP_EAGAIN) mp_raise_OSError(-rc);
        return mp_const_none;            // nothing, or retry on the next poll
    }
    vstr.len = got;
    char *payload = vstr.buf;
    nlr_buf_t nlr;
    if (nlr_push(&nlr) == 0) {
        mp_obj_t items[3];
        items[0] = mp_obj_new_bytes_from_vstr(&vstr);
        items[1] = mp_obj_new_int((mp_int_t)conn);   // <= 40 bits: a small int
        items[2] = mp_obj_new_bytes(peer, MEDCHAN_PEER_LEN);
        mp_obj_t tuple = mp_obj_new_tuple(3, items);
        nlr_pop();
        return tuple;
    }
    // Out of memory after the hand-over: the payload must not linger in an
    // unreachable GC block.
    memset(payload, 0, got);
    nlr_jump(nlr.ret_val);
}
MP_DEFINE_CONST_FUN_OBJ_1(medchan_recv_obj, medchan_recv);

static mp_obj_t medchan_send(mp_obj_t kind_obj, mp_obj_t conn_obj, mp_obj_t data_obj) {
    mp_buffer_info_t data;
    mp_get_buffer_raise(data_obj, &data, MP_BUFFER_READ);
    mp_int_t conn = mp_obj_get_int(conn_obj);
    if (conn < 0) mp_raise_OSError(MP_EINVAL);
    int rc = nexusai_medchan_send((unsigned int)mp_obj_get_int(kind_obj),
        (unsigned long long)conn, data.buf, (unsigned int)data.len);
    if (rc != 0) mp_raise_OSError(-rc);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_3(medchan_send_obj, medchan_send);

// peers(kind) -> [(conn: int, peer: bytes[32])]
static mp_obj_t medchan_peers(mp_obj_t kind_obj) {
    unsigned long long conns[MEDCHAN_MAX_PEERS];
    unsigned char peers[MEDCHAN_MAX_PEERS * MEDCHAN_PEER_LEN];
    int n = nexusai_medchan_peers((unsigned int)mp_obj_get_int(kind_obj),
        conns, peers, MEDCHAN_MAX_PEERS);
    if (n < 0) mp_raise_OSError(-n);
    mp_obj_t list = mp_obj_new_list(0, NULL);
    for (int i = 0; i < n; i++) {
        mp_obj_t pair[2];
        pair[0] = mp_obj_new_int((mp_int_t)conns[i]);
        pair[1] = mp_obj_new_bytes(peers + i * MEDCHAN_PEER_LEN, MEDCHAN_PEER_LEN);
        mp_obj_list_append(list, mp_obj_new_tuple(2, pair));
    }
    return list;
}
MP_DEFINE_CONST_FUN_OBJ_1(medchan_peers_obj, medchan_peers);

// status(kind) -> (dropped, pending)
static mp_obj_t medchan_status(mp_obj_t kind_obj) {
    unsigned int dropped = 0, pending = 0;
    int rc = nexusai_medchan_status((unsigned int)mp_obj_get_int(kind_obj),
        &dropped, &pending);
    if (rc != 0) mp_raise_OSError(-rc);
    mp_obj_t pair[2];
    pair[0] = mp_obj_new_int((mp_int_t)dropped);
    pair[1] = mp_obj_new_int((mp_int_t)pending);
    return mp_obj_new_tuple(2, pair);
}
MP_DEFINE_CONST_FUN_OBJ_1(medchan_status_obj, medchan_status);

// proto(op, data) -> bytes: the kernel's medical parsers and checkers
// (kernel/med_py.rs).  The shims fhir.py / hl7.py / dicom.py / ieee11073.py
// decode the reply.
extern int nexusai_medproto_call(unsigned int op, const unsigned char *data,
    unsigned int data_len, unsigned char **out_ptr, unsigned int *out_len);
extern void nexusai_fhir_free_buffer(unsigned char *ptr, unsigned int len);

static mp_obj_t medchan_proto(mp_obj_t op_obj, mp_obj_t data_obj) {
    // 9 and up wait on the network with the console and the service pump
    // running (2026-12-23): not from inside a running model / voice call.
    if (mp_obj_get_int(op_obj) >= 9) audio_tick_refuse();
    mp_buffer_info_t data;
    mp_get_buffer_raise(data_obj, &data, MP_BUFFER_READ);
    unsigned char *out = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_medproto_call((unsigned int)mp_obj_get_int(op_obj),
        data.buf, (unsigned int)data.len, &out, &out_len);
    if (rc != 0) mp_raise_OSError(-rc);
    // Copy into a Python bytes object, then give the kernel buffer back.
    // The copy cannot be skipped: an allocation failure here raises, so the
    // kernel buffer is freed through nlr.
    nlr_buf_t nlr;
    mp_obj_t result = mp_const_none;
    if (nlr_push(&nlr) == 0) {
        result = mp_obj_new_bytes(out, out_len);
        nlr_pop();
        nexusai_fhir_free_buffer(out, out_len);
    } else {
        nexusai_fhir_free_buffer(out, out_len);
        nlr_jump(nlr.ret_val);
    }
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_2(medchan_proto_obj, medchan_proto);

static const mp_rom_map_elem_t medchan_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__medchan) },
    { MP_ROM_QSTR(MP_QSTR_open), MP_ROM_PTR(&medchan_open_obj) },
    { MP_ROM_QSTR(MP_QSTR_close), MP_ROM_PTR(&medchan_close_obj) },
    { MP_ROM_QSTR(MP_QSTR_recv), MP_ROM_PTR(&medchan_recv_obj) },
    { MP_ROM_QSTR(MP_QSTR_send), MP_ROM_PTR(&medchan_send_obj) },
    { MP_ROM_QSTR(MP_QSTR_peers), MP_ROM_PTR(&medchan_peers_obj) },
    { MP_ROM_QSTR(MP_QSTR_status), MP_ROM_PTR(&medchan_status_obj) },
    { MP_ROM_QSTR(MP_QSTR_proto), MP_ROM_PTR(&medchan_proto_obj) },
};
MP_DEFINE_CONST_DICT(medchan_module_globals, medchan_module_globals_table);

const mp_obj_module_t mp_module_medchan = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&medchan_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__medchan, mp_module_medchan);

// ─── _app native module (2026-12-25) ───────────────────────────────────────
//
// Saved state and sign of life for app.py: call(op, data) -> bytes.  Every
// rule is in kernel/app_state.rs.
extern int nexusai_app_call(unsigned int op, const unsigned char *data,
    unsigned int data_len, unsigned char **out_ptr, unsigned int *out_len);

static mp_obj_t app_call(mp_obj_t op_obj, mp_obj_t data_obj) {
    mp_buffer_info_t data;
    mp_get_buffer_raise(data_obj, &data, MP_BUFFER_READ);
    unsigned char *out = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_app_call((unsigned int)mp_obj_get_int(op_obj),
        data.buf, (unsigned int)data.len, &out, &out_len);
    if (rc != 0) mp_raise_OSError(-rc);
    // The kernel buffer goes back also when bytes() raises.
    nlr_buf_t nlr;
    mp_obj_t result = mp_const_none;
    if (nlr_push(&nlr) == 0) {
        result = mp_obj_new_bytes(out, out_len);
        nlr_pop();
        nexusai_fhir_free_buffer(out, out_len);
    } else {
        nexusai_fhir_free_buffer(out, out_len);
        nlr_jump(nlr.ret_val);
    }
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_2(app_call_obj, app_call);

static const mp_rom_map_elem_t app_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__app) },
    { MP_ROM_QSTR(MP_QSTR_call), MP_ROM_PTR(&app_call_obj) },
};
MP_DEFINE_CONST_DICT(app_module_globals, app_module_globals_table);

const mp_obj_module_t mp_module_app = {
    .base = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&app_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__app, mp_module_app);

// ─── _bt native module (2026-12-19) ────────────────────────────────────────
//
// Bluetooth Low Energy for bluetooth.py.  One native: call(op, data) ->
// bytes.  Every rule (operator switch, agent origin, no pairing from a
// script) is in kernel/bt_ffi.rs.  The calls wait on the radio with the
// service pump running, so they are refused inside the tick of a running
// model / voice call like every other long native.
extern int nexusai_bt_call(unsigned int op, const unsigned char *data,
    unsigned int data_len, unsigned char **out_ptr, unsigned int *out_len);

static mp_obj_t bt_call(mp_obj_t op_obj, mp_obj_t data_obj) {
    audio_tick_refuse();
    mp_buffer_info_t data;
    mp_get_buffer_raise(data_obj, &data, MP_BUFFER_READ);
    unsigned char *out = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_bt_call((unsigned int)mp_obj_get_int(op_obj),
        data.buf, (unsigned int)data.len, &out, &out_len);
    if (rc != 0) mp_raise_OSError(-rc);
    // Copy, then give the kernel buffer back; freed through nlr when the
    // allocation of the bytes object raises.
    nlr_buf_t nlr;
    mp_obj_t result = mp_const_none;
    if (nlr_push(&nlr) == 0) {
        result = mp_obj_new_bytes(out, out_len);
        nlr_pop();
        nexusai_fhir_free_buffer(out, out_len);
    } else {
        nexusai_fhir_free_buffer(out, out_len);
        nlr_jump(nlr.ret_val);
    }
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_2(bt_call_obj, bt_call);

static const mp_rom_map_elem_t bt_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__bt) },
    { MP_ROM_QSTR(MP_QSTR_call), MP_ROM_PTR(&bt_call_obj) },
};
MP_DEFINE_CONST_DICT(bt_module_globals, bt_module_globals_table);

const mp_obj_module_t mp_module_bt = {
    .base = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&bt_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__bt, mp_module_bt);

// ─── _ieee11073 native module ──────────────────────────────────────────────

extern int nexusai_ieee11073_build_aarq(
    const unsigned char *system_id_ptr,
    unsigned int system_id_len,
    unsigned int specialization,
    unsigned int config_id,
    unsigned char **out_ptr,
    unsigned int *out_len);
extern int nexusai_ieee11073_build_prst_measurements(
    unsigned int invoke_id,
    const unsigned int *mdc_codes_ptr,
    const unsigned short *units_ptr,
    const short *values_ptr,
    const unsigned char *precisions_ptr,
    unsigned int count,
    unsigned char **out_ptr,
    unsigned int *out_len);
extern int nexusai_ieee11073_build_rlrq(
    unsigned int reason,
    unsigned char **out_ptr,
    unsigned int *out_len);

static mp_obj_t ieee11073_build_aarq(mp_obj_t system_id_obj, mp_obj_t specialization_obj, mp_obj_t config_id_obj) {
    mp_buffer_info_t system_id;
    mp_get_buffer_raise(system_id_obj, &system_id, MP_BUFFER_READ);
    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_ieee11073_build_aarq(
        system_id.buf, (unsigned int)system_id.len,
        (unsigned int)mp_obj_get_int(specialization_obj),
        (unsigned int)mp_obj_get_int(config_id_obj),
        &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_3(ieee11073_build_aarq_obj, ieee11073_build_aarq);

static mp_obj_t ieee11073_build_prst_measurements(mp_obj_t invoke_id_obj, mp_obj_t measurements_obj) {
    mp_obj_t *items;
    size_t count;
    mp_obj_get_array(measurements_obj, &count, &items);
#define IEEE11073_MAX_MEASUREMENTS 16
    if (count > IEEE11073_MAX_MEASUREMENTS) count = IEEE11073_MAX_MEASUREMENTS;
    unsigned int mdc_codes[IEEE11073_MAX_MEASUREMENTS];
    unsigned short units[IEEE11073_MAX_MEASUREMENTS];
    short values[IEEE11073_MAX_MEASUREMENTS];
    unsigned char precisions[IEEE11073_MAX_MEASUREMENTS];
    for (size_t i = 0; i < count; i++) {
        mp_obj_t *tup;
        size_t tlen;
        mp_obj_get_array(items[i], &tlen, &tup);
        if (tlen < 4) { count = i; break; }
        mdc_codes[i] = (unsigned int)mp_obj_get_int(tup[0]);
        units[i] = (unsigned short)mp_obj_get_int(tup[1]);
        values[i] = (short)mp_obj_get_int(tup[2]);
        precisions[i] = (unsigned char)mp_obj_get_int(tup[3]);
    }
    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_ieee11073_build_prst_measurements(
        (unsigned int)mp_obj_get_int(invoke_id_obj),
        mdc_codes, units, values, precisions, (unsigned int)count,
        &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_2(ieee11073_build_prst_measurements_obj, ieee11073_build_prst_measurements);

static mp_obj_t ieee11073_build_rlrq(mp_obj_t reason_obj) {
    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_ieee11073_build_rlrq((unsigned int)mp_obj_get_int(reason_obj), &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_1(ieee11073_build_rlrq_obj, ieee11073_build_rlrq);

static const mp_rom_map_elem_t ieee11073_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__ieee11073) },
    { MP_ROM_QSTR(MP_QSTR_build_aarq), MP_ROM_PTR(&ieee11073_build_aarq_obj) },
    { MP_ROM_QSTR(MP_QSTR_build_prst_measurements), MP_ROM_PTR(&ieee11073_build_prst_measurements_obj) },
    { MP_ROM_QSTR(MP_QSTR_build_rlrq), MP_ROM_PTR(&ieee11073_build_rlrq_obj) },
};
MP_DEFINE_CONST_DICT(ieee11073_module_globals, ieee11073_module_globals_table);

const mp_obj_module_t mp_module_ieee11073 = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&ieee11073_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__ieee11073, mp_module_ieee11073);

// ─── _dicom native module ──────────────────────────────────────────────────

extern int nexusai_dicom_build_associate_rq(
    const unsigned char *calling_ae_ptr, unsigned int calling_ae_len,
    const unsigned char *called_ae_ptr, unsigned int called_ae_len,
    const unsigned char *sop_class_ptr, unsigned int sop_class_len,
    const unsigned char *transfer_syntax_ptr, unsigned int transfer_syntax_len,
    unsigned int max_pdu_length,
    unsigned char **out_ptr, unsigned int *out_len);
extern int nexusai_dicom_build_cecho_rq(
    unsigned int message_id,
    unsigned char **out_ptr,
    unsigned int *out_len);

static mp_obj_t dicom_build_associate_rq(size_t n_args, const mp_obj_t *args) {
    mp_buffer_info_t b[4];
    for (int i = 0; i < 4; i++) {
        mp_get_buffer_raise(args[i], &b[i], MP_BUFFER_READ);
    }
    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_dicom_build_associate_rq(
        b[0].buf, b[0].len,
        b[1].buf, b[1].len,
        b[2].buf, b[2].len,
        b[3].buf, b[3].len,
        (unsigned int)mp_obj_get_int(args[4]),
        &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(dicom_build_associate_rq_obj, 5, 5, dicom_build_associate_rq);

static mp_obj_t dicom_build_cecho_rq(mp_obj_t message_id_obj) {
    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_dicom_build_cecho_rq((unsigned int)mp_obj_get_int(message_id_obj), &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_1(dicom_build_cecho_rq_obj, dicom_build_cecho_rq);

static const mp_rom_map_elem_t dicom_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__dicom) },
    { MP_ROM_QSTR(MP_QSTR_build_associate_rq), MP_ROM_PTR(&dicom_build_associate_rq_obj) },
    { MP_ROM_QSTR(MP_QSTR_build_cecho_rq), MP_ROM_PTR(&dicom_build_cecho_rq_obj) },
};
MP_DEFINE_CONST_DICT(dicom_module_globals, dicom_module_globals_table);

const mp_obj_module_t mp_module_dicom = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&dicom_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__dicom, mp_module_dicom);

// ─── _smart_auth native module ─────────────────────────────────────────────

extern int nexusai_smart_build_jwt_assertion(
    const unsigned char *iss_ptr, unsigned int iss_len,
    const unsigned char *sub_ptr, unsigned int sub_len,
    const unsigned char *aud_ptr, unsigned int aud_len,
    const unsigned char *jti_ptr, unsigned int jti_len,
    unsigned long long exp,
    const unsigned char *private_key_ptr, unsigned int private_key_len,
    unsigned char **out_ptr, unsigned int *out_len);
extern int nexusai_smart_build_token_request_body(
    const unsigned char *assertion_ptr, unsigned int assertion_len,
    const unsigned char *scope_ptr, unsigned int scope_len,
    unsigned char **out_ptr, unsigned int *out_len);
extern int nexusai_smart_parse_access_token(
    const unsigned char *json_ptr, unsigned int json_len,
    unsigned char **out_ptr, unsigned int *out_len);
extern int nexusai_smart_parse_token_type(
    const unsigned char *json_ptr, unsigned int json_len,
    unsigned char **out_ptr, unsigned int *out_len);
extern int nexusai_smart_parse_expires_in(
    const unsigned char *json_ptr, unsigned int json_len);

static mp_obj_t smart_build_jwt_assertion(size_t n_args, const mp_obj_t *args) {
    mp_buffer_info_t b[4];
    for (int i = 0; i < 4; i++) {
        mp_get_buffer_raise(args[i], &b[i], MP_BUFFER_READ);
    }
    mp_buffer_info_t private_key;
    mp_get_buffer_raise(args[5], &private_key, MP_BUFFER_READ);
    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_smart_build_jwt_assertion(
        b[0].buf, b[0].len,
        b[1].buf, b[1].len,
        b[2].buf, b[2].len,
        b[3].buf, b[3].len,
        (unsigned long long)mp_obj_get_int_truncated(args[4]),
        private_key.buf, private_key.len,
        &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(smart_build_jwt_assertion_obj, 6, 6, smart_build_jwt_assertion);

static mp_obj_t smart_build_token_request_body(mp_obj_t assertion_obj, mp_obj_t scope_obj) {
    mp_buffer_info_t assertion;
    mp_buffer_info_t scope;
    mp_get_buffer_raise(assertion_obj, &assertion, MP_BUFFER_READ);
    mp_get_buffer_raise(scope_obj, &scope, MP_BUFFER_READ);
    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_smart_build_token_request_body(
        assertion.buf, assertion.len,
        scope.buf, scope.len,
        &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_2(smart_build_token_request_body_obj, smart_build_token_request_body);

static mp_obj_t smart_parse_access_token(mp_obj_t json_obj) {
    mp_buffer_info_t json;
    mp_get_buffer_raise(json_obj, &json, MP_BUFFER_READ);
    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_smart_parse_access_token(json.buf, json.len, &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_1(smart_parse_access_token_obj, smart_parse_access_token);

static mp_obj_t smart_parse_token_type(mp_obj_t json_obj) {
    mp_buffer_info_t json;
    mp_get_buffer_raise(json_obj, &json, MP_BUFFER_READ);
    unsigned char *out_ptr = NULL;
    unsigned int out_len = 0;
    int rc = nexusai_smart_parse_token_type(json.buf, json.len, &out_ptr, &out_len);
    if (rc != 0 || out_ptr == NULL) return mp_const_none;
    mp_obj_t result = mp_obj_new_bytes(out_ptr, out_len);
    nexusai_fhir_free_buffer(out_ptr, out_len);
    return result;
}
MP_DEFINE_CONST_FUN_OBJ_1(smart_parse_token_type_obj, smart_parse_token_type);

static mp_obj_t smart_parse_expires_in(mp_obj_t json_obj) {
    mp_buffer_info_t json;
    mp_get_buffer_raise(json_obj, &json, MP_BUFFER_READ);
    int rc = nexusai_smart_parse_expires_in(json.buf, json.len);
    if (rc < 0) return mp_const_none;
    return mp_obj_new_int(rc);
}
MP_DEFINE_CONST_FUN_OBJ_1(smart_parse_expires_in_obj, smart_parse_expires_in);

static const mp_rom_map_elem_t smart_auth_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__smart_auth) },
    { MP_ROM_QSTR(MP_QSTR_build_jwt_assertion), MP_ROM_PTR(&smart_build_jwt_assertion_obj) },
    { MP_ROM_QSTR(MP_QSTR_build_token_request_body), MP_ROM_PTR(&smart_build_token_request_body_obj) },
    { MP_ROM_QSTR(MP_QSTR_parse_access_token), MP_ROM_PTR(&smart_parse_access_token_obj) },
    { MP_ROM_QSTR(MP_QSTR_parse_token_type), MP_ROM_PTR(&smart_parse_token_type_obj) },
    { MP_ROM_QSTR(MP_QSTR_parse_expires_in), MP_ROM_PTR(&smart_parse_expires_in_obj) },
};
MP_DEFINE_CONST_DICT(smart_auth_module_globals, smart_auth_module_globals_table);

const mp_obj_module_t mp_module_smart_auth = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&smart_auth_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__smart_auth, mp_module_smart_auth);

// ─────────────────────────────────────────────────────────────────────────────
// _memory - persistent encrypted KV memory for the AI runtime.
//
// Both the OS (Rust CLI / kernel) and Python scripts share the same on-disk
// store via src/kernel/ai_memory.rs.  Per-user namespacing (user_id 0 = system
// view), AES-256-GCM at rest, HIPAA audit on every op, optional PHI flag.
// ─────────────────────────────────────────────────────────────────────────────

extern int nexusai_memory_set(unsigned int user_id,
                              const unsigned char *key_ptr, unsigned int key_len,
                              const unsigned char *value_ptr, unsigned int value_len,
                              unsigned int phi_flag);
extern int nexusai_memory_get(unsigned int user_id,
                              const unsigned char *key_ptr, unsigned int key_len,
                              unsigned char *out_ptr, unsigned int out_cap,
                              unsigned int *out_len);
extern int nexusai_memory_forget(unsigned int user_id,
                                 const unsigned char *key_ptr, unsigned int key_len);
extern int nexusai_memory_list(unsigned int user_id,
                               unsigned char *out_ptr, unsigned int out_cap,
                               unsigned int *out_len);
extern unsigned int nexusai_memory_count(unsigned int user_id);
extern int nexusai_memory_commit(void);

// Convert FFI error code → MicroPython exception.  Negative codes from
// ai_memory.rs::MEMORY_E_* map onto OSError/ValueError so Python callers
// see a typed exception, not an opaque integer.
static void memory_raise_for_rc(int rc) {
    if (rc == 0) return;
    // MicroPython's built-in exception set is smaller than CPython's — no
    // PermissionError/KeyError types in the embedded build.  Fall back to
    // OSError for "denied" semantics (errno tells the caller which kind)
    // and a custom ValueError message for "not found".
    switch (rc) {
        case -1:  mp_raise_ValueError("invalid argument"); break;
        case -2:  mp_raise_OSError(MP_EACCES); break;
        case -3:  mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("memory: HIPAA not ready for PHI write")); break;
        case -4:  mp_raise_ValueError("memory: key too large"); break;
        case -5:  mp_raise_ValueError("memory: value too large"); break;
        case -6:  mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("memory: store full")); break;
        case -7:  mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("memory: crypto failed")); break;
        case -8:  mp_raise_OSError(MP_EIO); break;
        case -9:  mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("memory: store corrupt")); break;
        case -10: mp_raise_ValueError("memory: output buffer too small"); break;
        case -11: mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("memory: key not found")); break;
        default:  mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("memory: unknown error")); break;
    }
}

/* _memory.set(user_id: int, key: str, value: bytes, phi: bool = False) -> None */
static mp_obj_t memory_set(size_t n_args, const mp_obj_t *args) {
    unsigned int user_id = (unsigned int)mp_obj_get_int(args[0]);
    size_t key_len;
    const char *key = mp_obj_str_get_data(args[1], &key_len);
    mp_buffer_info_t buf;
    mp_get_buffer_raise(args[2], &buf, MP_BUFFER_READ);
    unsigned int phi = (n_args >= 4 && mp_obj_is_true(args[3])) ? 1u : 0u;
    int rc = nexusai_memory_set(user_id,
                                (const unsigned char *)key, (unsigned int)key_len,
                                (const unsigned char *)buf.buf, (unsigned int)buf.len,
                                phi);
    memory_raise_for_rc(rc);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(memory_set_obj, 3, 4, memory_set);

/* _memory.get(user_id: int, key: str) -> bytes | None
 * Returns None on KeyError so callers can avoid the try/except dance for
 * the common "first read of a new key" path. */
static mp_obj_t memory_get(mp_obj_t user_obj, mp_obj_t key_obj) {
    unsigned int user_id = (unsigned int)mp_obj_get_int(user_obj);
    size_t key_len;
    const char *key = mp_obj_str_get_data(key_obj, &key_len);
    // Two-phase read: probe size, then allocate, then copy.  Simpler than
    // a fixed-size scratch buffer and handles the full MAX_VALUE_BYTES.
    unsigned int needed = 0;
    int rc = nexusai_memory_get(user_id,
                                (const unsigned char *)key, (unsigned int)key_len,
                                NULL, 0, &needed);
    if (rc == -11) {
        return mp_const_none;  // not found
    }
    if (rc != 0 && rc != -10) {  // -10 = buffer-too-small, expected on the probe
        memory_raise_for_rc(rc);
    }
    if (needed == 0) {
        return mp_obj_new_bytes((const byte *)"", 0);
    }
    byte *buf = m_new(byte, needed);
    rc = nexusai_memory_get(user_id,
                            (const unsigned char *)key, (unsigned int)key_len,
                            buf, needed, &needed);
    if (rc != 0) {
        m_del(byte, buf, needed);
        memory_raise_for_rc(rc);
    }
    mp_obj_t out = mp_obj_new_bytes(buf, needed);
    m_del(byte, buf, needed);
    return out;
}
MP_DEFINE_CONST_FUN_OBJ_2(memory_get_obj, memory_get);

/* _memory.forget(user_id: int, key: str) -> bool
 * Returns True if an entry was removed, False otherwise. */
static mp_obj_t memory_forget(mp_obj_t user_obj, mp_obj_t key_obj) {
    unsigned int user_id = (unsigned int)mp_obj_get_int(user_obj);
    size_t key_len;
    const char *key = mp_obj_str_get_data(key_obj, &key_len);
    int rc = nexusai_memory_forget(user_id,
                                   (const unsigned char *)key, (unsigned int)key_len);
    if (rc == -11) return mp_const_false;
    if (rc != 0) memory_raise_for_rc(rc);
    return mp_const_true;
}
MP_DEFINE_CONST_FUN_OBJ_2(memory_forget_obj, memory_forget);

/* _memory.list(user_id: int) -> list[str]
 * Returns keys owned by user_id, or all keys when user_id == 0. */
static mp_obj_t memory_list(mp_obj_t user_obj) {
    unsigned int user_id = (unsigned int)mp_obj_get_int(user_obj);
    unsigned int needed = 0;
    int rc = nexusai_memory_list(user_id, NULL, 0, &needed);
    if (rc != 0 && rc != -10) memory_raise_for_rc(rc);
    if (needed == 0) {
        return mp_obj_new_list(0, NULL);
    }
    byte *buf = m_new(byte, needed);
    rc = nexusai_memory_list(user_id, buf, needed, &needed);
    if (rc != 0) {
        m_del(byte, buf, needed);
        memory_raise_for_rc(rc);
    }
    // Newline-delimited UTF-8 → list[str].
    mp_obj_t out = mp_obj_new_list(0, NULL);
    unsigned int start = 0;
    for (unsigned int i = 0; i <= needed; ++i) {
        if (i == needed || buf[i] == '\n') {
            mp_obj_list_append(out, mp_obj_new_str((const char *)&buf[start], i - start));
            start = i + 1;
        }
    }
    m_del(byte, buf, needed);
    return out;
}
MP_DEFINE_CONST_FUN_OBJ_1(memory_list_obj, memory_list);

/* _memory.count(user_id: int) -> int */
static mp_obj_t memory_count(mp_obj_t user_obj) {
    unsigned int user_id = (unsigned int)mp_obj_get_int(user_obj);
    return mp_obj_new_int(nexusai_memory_count(user_id));
}
MP_DEFINE_CONST_FUN_OBJ_1(memory_count_obj, memory_count);

/* _memory.commit() -> None — flush in-RAM mutations to disk. */
static mp_obj_t memory_commit(void) {
    int rc = nexusai_memory_commit();
    memory_raise_for_rc(rc);
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(memory_commit_obj, memory_commit);

static const mp_rom_map_elem_t memory_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__memory) },
    { MP_ROM_QSTR(MP_QSTR_set),      MP_ROM_PTR(&memory_set_obj) },
    { MP_ROM_QSTR(MP_QSTR_get),      MP_ROM_PTR(&memory_get_obj) },
    { MP_ROM_QSTR(MP_QSTR_forget),   MP_ROM_PTR(&memory_forget_obj) },
    { MP_ROM_QSTR(MP_QSTR_list),     MP_ROM_PTR(&memory_list_obj) },
    { MP_ROM_QSTR(MP_QSTR_count),    MP_ROM_PTR(&memory_count_obj) },
    { MP_ROM_QSTR(MP_QSTR_commit),   MP_ROM_PTR(&memory_commit_obj) },
};
MP_DEFINE_CONST_DICT(memory_module_globals, memory_module_globals_table);

const mp_obj_module_t mp_module__memory = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&memory_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__memory, mp_module__memory);

// ─────────────────────────────────────────────────────────────────────────────
// _rag - OS-native hybrid vector + graph retrieval bridge.
//
// Backed by src/kernel/rag.rs. Python-facing query helpers return a list of
// `(path_label, chunk_text)` tuples so higher-level shims can stay simple.
// ─────────────────────────────────────────────────────────────────────────────

extern int nexusai_rag_index_text(const unsigned char *path_ptr, unsigned int path_len,
                                  const unsigned char *data_ptr, unsigned int data_len);
extern int nexusai_rag_query(const unsigned char *query_ptr, unsigned int query_len,
                             unsigned int k, unsigned int *out_ptr,
                             unsigned int out_cap, unsigned int *out_len);
extern int nexusai_rag_query_graph(const unsigned char *query_ptr, unsigned int query_len,
                                   unsigned int k, unsigned int *out_ptr,
                                   unsigned int out_cap, unsigned int *out_len);
extern int nexusai_rag_chunk_path(unsigned int idx, unsigned char *out_ptr,
                                  unsigned int out_cap, unsigned int *out_len);
extern int nexusai_rag_chunk_text(unsigned int idx, unsigned char *out_ptr,
                                  unsigned int out_cap, unsigned int *out_len);
extern void nexusai_rag_clear(void);
extern unsigned int nexusai_rag_count(void);
extern int nexusai_rag_save(void);
extern int nexusai_rag_load(void);

#define RAG_TEXT_MAX 256u
#define RAG_PATH_MAX 64u
#define RAG_QUERY_MAX_K 6u

static void rag_raise_for_rc(int rc) {
    if (rc == 0) return;
    switch (rc) {
        case -1:  mp_raise_ValueError("invalid argument"); break;
        case -10: mp_raise_ValueError("rag: output buffer too small"); break;
        case -11: mp_raise_ValueError("rag: chunk not found"); break;
        default:  mp_raise_msg(&mp_type_RuntimeError, MP_ERROR_TEXT("rag: unknown error")); break;
    }
}

static mp_obj_t rag_clear(void) {
    nexusai_rag_clear();
    return mp_const_none;
}
MP_DEFINE_CONST_FUN_OBJ_0(rag_clear_obj, rag_clear);

static mp_obj_t rag_count(void) {
    return mp_obj_new_int_from_uint(nexusai_rag_count());
}
MP_DEFINE_CONST_FUN_OBJ_0(rag_count_obj, rag_count);

static mp_obj_t rag_save(void) {
    return nexusai_rag_save() ? mp_const_true : mp_const_false;
}
MP_DEFINE_CONST_FUN_OBJ_0(rag_save_obj, rag_save);

static mp_obj_t rag_load(void) {
    return nexusai_rag_load() ? mp_const_true : mp_const_false;
}
MP_DEFINE_CONST_FUN_OBJ_0(rag_load_obj, rag_load);

static mp_obj_t rag_index_text(mp_obj_t path_obj, mp_obj_t data_obj) {
    audio_tick_refuse();
    size_t path_len;
    const char *path = mp_obj_str_get_data(path_obj, &path_len);
    mp_buffer_info_t data;
    mp_get_buffer_raise(data_obj, &data, MP_BUFFER_READ);
    int rc = nexusai_rag_index_text((const unsigned char *)path, (unsigned int)path_len,
                                    (const unsigned char *)data.buf, (unsigned int)data.len);
    if (rc < 0) {
        rag_raise_for_rc(rc);
    }
    return mp_obj_new_int(rc);
}
MP_DEFINE_CONST_FUN_OBJ_2(rag_index_text_obj, rag_index_text);

static mp_obj_t rag_query_common(mp_obj_t query_obj, mp_obj_t k_obj, bool graph) {
    audio_tick_refuse();
    size_t query_len;
    const char *query = mp_obj_str_get_data(query_obj, &query_len);
    unsigned int k = (unsigned int)mp_obj_get_int(k_obj);
    if (k == 0) {
        return mp_obj_new_list(0, NULL);
    }

    unsigned int indices[RAG_QUERY_MAX_K] = {0};
    unsigned int out_len = 0;
    int rc = graph
        ? nexusai_rag_query_graph((const unsigned char *)query, (unsigned int)query_len,
                                  k, indices, RAG_QUERY_MAX_K, &out_len)
        : nexusai_rag_query((const unsigned char *)query, (unsigned int)query_len,
                            k, indices, RAG_QUERY_MAX_K, &out_len);
    rag_raise_for_rc(rc);

    mp_obj_t out = mp_obj_new_list(0, NULL);
    for (unsigned int i = 0; i < out_len && i < RAG_QUERY_MAX_K; ++i) {
        unsigned char path_buf[RAG_PATH_MAX] = {0};
        unsigned char text_buf[RAG_TEXT_MAX] = {0};
        unsigned int path_len = 0;
        unsigned int text_len = 0;

        rc = nexusai_rag_chunk_path(indices[i], path_buf, RAG_PATH_MAX, &path_len);
        rag_raise_for_rc(rc);
        rc = nexusai_rag_chunk_text(indices[i], text_buf, RAG_TEXT_MAX, &text_len);
        rag_raise_for_rc(rc);

        mp_obj_t tuple_items[2];
        tuple_items[0] = mp_obj_new_str((const char *)path_buf, path_len);
        tuple_items[1] = mp_obj_new_str((const char *)text_buf, text_len);
        mp_obj_list_append(out, mp_obj_new_tuple(2, tuple_items));
    }
    return out;
}

static mp_obj_t rag_query(mp_obj_t query_obj, mp_obj_t k_obj) {
    return rag_query_common(query_obj, k_obj, false);
}
MP_DEFINE_CONST_FUN_OBJ_2(rag_query_obj, rag_query);

static mp_obj_t rag_query_graph(mp_obj_t query_obj, mp_obj_t k_obj) {
    return rag_query_common(query_obj, k_obj, true);
}
MP_DEFINE_CONST_FUN_OBJ_2(rag_query_graph_obj, rag_query_graph);

static const mp_rom_map_elem_t rag_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),    MP_ROM_QSTR(MP_QSTR__rag) },
    { MP_ROM_QSTR(MP_QSTR_clear),       MP_ROM_PTR(&rag_clear_obj) },
    { MP_ROM_QSTR(MP_QSTR_count),       MP_ROM_PTR(&rag_count_obj) },
    { MP_ROM_QSTR(MP_QSTR_index_text),  MP_ROM_PTR(&rag_index_text_obj) },
    { MP_ROM_QSTR(MP_QSTR_load),        MP_ROM_PTR(&rag_load_obj) },
    { MP_ROM_QSTR(MP_QSTR_query),       MP_ROM_PTR(&rag_query_obj) },
    { MP_ROM_QSTR(MP_QSTR_query_graph), MP_ROM_PTR(&rag_query_graph_obj) },
    { MP_ROM_QSTR(MP_QSTR_save),        MP_ROM_PTR(&rag_save_obj) },
};
MP_DEFINE_CONST_DICT(rag_module_globals, rag_module_globals_table);

const mp_obj_module_t mp_module__rag = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&rag_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__rag, mp_module__rag);

// ─── _skills module ──────────────────────────────────────────────────────────

extern int32_t nexusai_skill_add(const uint8_t *name_ptr, uint32_t name_len,
                                  const uint8_t *content_ptr, uint32_t content_len);
extern int32_t nexusai_skill_get(const uint8_t *name_ptr, uint32_t name_len,
                                  uint8_t *out_ptr, uint32_t out_cap, uint32_t *out_len);
extern int32_t nexusai_skill_list(uint8_t *out_ptr, uint32_t out_cap, uint32_t *out_len);
extern int32_t nexusai_skill_remove(const uint8_t *name_ptr, uint32_t name_len);

static mp_obj_t skill_add_py(mp_obj_t name_obj, mp_obj_t content_obj) {
    mp_uint_t name_len; const char *name_ptr = mp_obj_str_get_data(name_obj, &name_len);
    mp_uint_t content_len; const char *content_ptr = mp_obj_str_get_data(content_obj, &content_len);
    int32_t rc = nexusai_skill_add((const uint8_t *)name_ptr, (uint32_t)name_len,
                                    (const uint8_t *)content_ptr, (uint32_t)content_len);
    return mp_obj_new_int(rc);
}
static MP_DEFINE_CONST_FUN_OBJ_2(skill_add_obj, skill_add_py);

static mp_obj_t skill_get_py(mp_obj_t name_obj) {
    mp_uint_t name_len; const char *name_ptr = mp_obj_str_get_data(name_obj, &name_len);
    uint32_t out_len = 0;
    int32_t rc = nexusai_skill_get((const uint8_t *)name_ptr, (uint32_t)name_len,
                                    nx_native_buf.skill_get, sizeof(nx_native_buf.skill_get), &out_len);
    if (rc != 0) return mp_const_none;
    return mp_obj_new_str((const char *)nx_native_buf.skill_get, (size_t)out_len);
}
static MP_DEFINE_CONST_FUN_OBJ_1(skill_get_obj, skill_get_py);

static mp_obj_t skill_list_py(void) {
    uint32_t out_len = 0;
    int32_t rc = nexusai_skill_list(nx_native_buf.skill_list, sizeof(nx_native_buf.skill_list), &out_len);
    if (rc != 0) return mp_const_none;
    return mp_obj_new_str((const char *)nx_native_buf.skill_list, (size_t)out_len);
}
static MP_DEFINE_CONST_FUN_OBJ_0(skill_list_obj, skill_list_py);

static mp_obj_t skill_remove_py(mp_obj_t name_obj) {
    mp_uint_t name_len; const char *name_ptr = mp_obj_str_get_data(name_obj, &name_len);
    int32_t rc = nexusai_skill_remove((const uint8_t *)name_ptr, (uint32_t)name_len);
    return mp_obj_new_int(rc);
}
static MP_DEFINE_CONST_FUN_OBJ_1(skill_remove_obj, skill_remove_py);

static const mp_rom_map_elem_t skills_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__skills) },
    { MP_ROM_QSTR(MP_QSTR_add),    MP_ROM_PTR(&skill_add_obj) },
    { MP_ROM_QSTR(MP_QSTR_get),    MP_ROM_PTR(&skill_get_obj) },
    { MP_ROM_QSTR(MP_QSTR_list),   MP_ROM_PTR(&skill_list_obj) },
    { MP_ROM_QSTR(MP_QSTR_remove), MP_ROM_PTR(&skill_remove_obj) },
};
MP_DEFINE_CONST_DICT(skills_module_globals, skills_module_globals_table);

const mp_obj_module_t mp_module__skills = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&skills_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__skills, mp_module__skills);

// ─── _genesis module ─────────────────────────────────────────────────────────

extern int32_t nexusai_genesis_env_create(const uint8_t *name_ptr, uint32_t name_len,
                                           const uint8_t *desc_ptr, uint32_t desc_len);
extern int32_t nexusai_genesis_env_list(uint8_t *out_ptr, uint32_t out_cap, uint32_t *out_len);
extern int32_t nexusai_genesis_env_spawn(const uint8_t *env_ptr, uint32_t env_len,
                                          const uint8_t *task_ptr, uint32_t task_len,
                                          uint8_t *out_ptr, uint32_t out_cap, uint32_t *out_len);

static mp_obj_t genesis_env_create_py(mp_obj_t name_obj, mp_obj_t desc_obj) {
    mp_uint_t name_len; const char *name_ptr = mp_obj_str_get_data(name_obj, &name_len);
    mp_uint_t desc_len; const char *desc_ptr = mp_obj_str_get_data(desc_obj, &desc_len);
    int32_t rc = nexusai_genesis_env_create((const uint8_t *)name_ptr, (uint32_t)name_len,
                                             (const uint8_t *)desc_ptr, (uint32_t)desc_len);
    return mp_obj_new_int(rc);
}
static MP_DEFINE_CONST_FUN_OBJ_2(genesis_env_create_obj, genesis_env_create_py);

static mp_obj_t genesis_env_list_py(void) {
    uint32_t out_len = 0;
    int32_t rc = nexusai_genesis_env_list(nx_native_buf.genesis_list, sizeof(nx_native_buf.genesis_list), &out_len);
    if (rc != 0) return mp_const_none;
    return mp_obj_new_str((const char *)nx_native_buf.genesis_list, (size_t)out_len);
}
static MP_DEFINE_CONST_FUN_OBJ_0(genesis_env_list_obj, genesis_env_list_py);

static mp_obj_t genesis_env_spawn_py(mp_obj_t env_obj, mp_obj_t task_obj) {
    mp_uint_t env_len; const char *env_ptr = mp_obj_str_get_data(env_obj, &env_len);
    mp_uint_t task_len; const char *task_ptr = mp_obj_str_get_data(task_obj, &task_len);
    uint32_t out_len = 0;
    int32_t rc = nexusai_genesis_env_spawn((const uint8_t *)env_ptr, (uint32_t)env_len,
                                            (const uint8_t *)task_ptr, (uint32_t)task_len,
                                            nx_native_buf.genesis_spawn, sizeof(nx_native_buf.genesis_spawn), &out_len);
    if (rc != 0) return mp_const_none;
    return mp_obj_new_str((const char *)nx_native_buf.genesis_spawn, (size_t)out_len);
}
static MP_DEFINE_CONST_FUN_OBJ_2(genesis_env_spawn_obj, genesis_env_spawn_py);

static const mp_rom_map_elem_t genesis_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__genesis) },
    { MP_ROM_QSTR(MP_QSTR_env_create), MP_ROM_PTR(&genesis_env_create_obj) },
    { MP_ROM_QSTR(MP_QSTR_env_list),   MP_ROM_PTR(&genesis_env_list_obj) },
    { MP_ROM_QSTR(MP_QSTR_env_spawn),  MP_ROM_PTR(&genesis_env_spawn_obj) },
};
MP_DEFINE_CONST_DICT(genesis_module_globals, genesis_module_globals_table);

const mp_obj_module_t mp_module__genesis = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&genesis_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__genesis, mp_module__genesis);

// ─── Names the stock C modules do not have (2026-12-22) ──────────────────────
//
// `math.gcd`, `random.shuffle`, `collections.Counter`, ...: the VM asks here
// when a name is not in the module.  They live in small Python files, loaded
// at the first use, so an app that never needs them pays nothing.
static void stdlibx_attr(qstr module, qstr attr, mp_obj_t *dest) {
    const char *name = qstr_str(attr);
    if (dest[0] != MP_OBJ_NULL || name[0] == '_') {
        return; // a store or delete stays refused; the files' own _names stay hidden
    }
    mp_obj_t x = mp_import_name(module, mp_const_none, MP_OBJ_NEW_SMALL_INT(0));
    mp_load_method_maybe(x, attr, dest);
}

// Not static: the table that calls these is generated into py/objmodule.c.
void nexusai_math_attr(mp_obj_t self, qstr attr, mp_obj_t *dest) {
    (void)self;
    stdlibx_attr(MP_QSTR__mathx, attr, dest);
}
void nexusai_random_attr(mp_obj_t self, qstr attr, mp_obj_t *dest) {
    (void)self;
    stdlibx_attr(MP_QSTR__randomx, attr, dest);
}
void nexusai_collections_attr(mp_obj_t self, qstr attr, mp_obj_t *dest) {
    (void)self;
    stdlibx_attr(MP_QSTR__collectionsx, attr, dest);
}

// binascii.crc32(data, value=0): upstream exports its own only with `deflate`.
static mp_obj_t binascii_crc32(size_t n_args, const mp_obj_t *args) {
    mp_buffer_info_t buf;
    mp_get_buffer_raise(args[0], &buf, MP_BUFFER_READ);
    uint32_t crc = ~(uint32_t)(n_args > 1 ? mp_obj_get_int_truncated(args[1]) : 0);
    const unsigned char *p = buf.buf;
    for (size_t i = 0; i < buf.len; i++) {
        crc ^= p[i];
        for (int bit = 0; bit < 8; bit++) {
            crc = (crc >> 1) ^ (0xEDB88320u & (0u - (crc & 1u)));
        }
    }
    return mp_obj_new_int_from_uint((uint32_t)~crc);
}
static MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(binascii_crc32_obj, 1, 2, binascii_crc32);

void nexusai_binascii_attr(mp_obj_t self, qstr attr, mp_obj_t *dest) {
    (void)self;
    if (dest[0] == MP_OBJ_NULL && attr == MP_QSTR_crc32) {
        dest[0] = MP_OBJ_FROM_PTR(&binascii_crc32_obj);
    }
}

MP_REGISTER_MODULE_DELEGATION(mp_module_math, nexusai_math_attr);
MP_REGISTER_MODULE_DELEGATION(mp_module_random, nexusai_random_attr);
MP_REGISTER_MODULE_DELEGATION(mp_module_collections, nexusai_collections_attr);
MP_REGISTER_MODULE_DELEGATION(mp_module_binascii, nexusai_binascii_attr);

// mp_initialized is defined earlier in this file (ahead of nexusai_gc_info).

// Returns 1 on success, 0 on failure (heap allocation refused — usually
// because the page-frame allocator has no free frames). Callers must check
// the return value before invoking exec/exec_repl.
int nexusai_micropython_init(void) {
    if (mp_initialized) return 1;
    // GC heap allocation.  (The 0xA55A guard-canary instrumentation that used to
    // over-allocate a band on each side was REMOVED 2026-06-03: the canary value
    // itself (0xA55A0000A55A....) was surfacing inside live VM state in the
    // recurring GUI crash — i.e. the diagnostic had become a corruption source /
    // confound rather than a detector — and it is explicitly "remove once root
    // cause found".  gc_guard_lo/hi stay NULL so nexusai_gc_canary_check() is an
    // automatic no-op.)
    // Memory of an earlier start is used again (2026-12-24): after a reset
    // that failed half-way a second start must not take another 33 MiB.
    unsigned char *gc_raw = (unsigned char *)gc_heap_ptr;
    if (!gc_raw) {
        gc_raw = (unsigned char *)nexusai_alloc_frames(MICROPY_GC_HEAP_SIZE);
    }
    if (!gc_raw) {
        return 0; /* heap alloc failed — mp_initialized stays 0 */
    }
    gc_guard_lo = NULL;
    gc_guard_hi = NULL;
    gc_heap_ptr = (char *)gc_raw;
    // Log the heap layout so an aliasing allocation (framebuffer range overlapping
    // this window — compare against the VGA_FB range printed at display init) is
    // immediately obvious.
    import_diag_write("GC_HEAP heap=0x");
    gc_diag_hex64((unsigned long)gc_heap_ptr);
    import_diag_write(" heap_end=0x");
    gc_diag_hex64((unsigned long)(gc_heap_ptr + MICROPY_GC_HEAP_SIZE));
    import_diag_write("\n");
    /* Register the GC heap range in the memory-agent overlap registry. */
    extern int nexusai_memagent_register_region(const unsigned char *tag, unsigned int tag_len,
                                                unsigned long base, unsigned long end);
    nexusai_memagent_register_region((const unsigned char *)"gc_heap", 7,
        (unsigned long)gc_heap_ptr,
        (unsigned long)(gc_heap_ptr + MICROPY_GC_HEAP_SIZE));
    gc_init(gc_heap_ptr, gc_heap_ptr + MICROPY_GC_HEAP_SIZE);
    mp_stack_ctrl_init();
    mp_init();
#if MICROPY_ENABLE_PYSTACK
    // Allocate the Python execution stack pool.  Must happen AFTER mp_init
    // because mp_init zeros MP_STATE_THREAD which holds the pystack_*
    // pointers.  mp_pystack_init writes pystack_start/cur/end into the
    // current thread state.
    if (!pystack_ptr) {
        pystack_ptr = (uint8_t *)nexusai_alloc_frames(MICROPY_PYSTACK_SIZE);
    }
    if (pystack_ptr) {
        mp_pystack_init(pystack_ptr, pystack_ptr + MICROPY_PYSTACK_SIZE);
    }
    // If allocation failed, mp_pystack_init is skipped — but functions that
    // call mp_pystack_alloc will then trap on a NULL pystack.  Treat alloc
    // failure as fatal init failure so callers don't run into that.
    else {
        return 0;
    }
#endif
    nexusai_gc_canary_check("post_init");
    mp_initialized = 1;
    return 1;
}

// Returns true if the given exception object is a SystemExit (raised by sys.exit()).
// In that case we treat execution as successful and suppress the traceback.
#if MICROPY_PY_SYS && MICROPY_PY_SYS_EXIT
static bool is_system_exit(mp_obj_t exc) {
    return mp_obj_is_exception_instance(exc) &&
           mp_obj_exception_match(exc, &mp_type_SystemExit);
}
#else
static bool is_system_exit(mp_obj_t exc) { (void)exc; return false; }
#endif

// Last raised exception's TYPE NAME (e.g. "SyntaxError", "RuntimeError"),
// captured at the exception site for the Rust recovery classifier. Type
// objects are static .rodata, so reading their qstr name is GC-safe even on
// the exec failure path. NUL-terminated; empty string if none/cleared.
static char nexusai_last_exc_type[48];

static void nexusai_set_last_exc_type(mp_obj_t exc) {
    nexusai_last_exc_type[0] = '\0';
    if (exc == MP_OBJ_NULL) {
        return;
    }
    const mp_obj_type_t *t = mp_obj_get_type(exc);
    if (t == NULL) {
        return;
    }
    const char *name = qstr_str(t->name);
    if (name == NULL) {
        return;
    }
    unsigned int i = 0;
    while (name[i] != '\0' && i < sizeof(nexusai_last_exc_type) - 1) {
        nexusai_last_exc_type[i] = name[i];
        i++;
    }
    nexusai_last_exc_type[i] = '\0';
}

// Last raised exception's FULL RENDERED TEXT, e.g.
//   Traceback (most recent call last):
//     File "<stdin>", line 23, in <module>
//   NameError: name not defined
// The type name alone (above) tells the Rust classifier WHAT broke; this tells
// the repair prompt WHERE and WHICH NAME, which is what the local-synthesis
// retry feedback claims to carry ("use the traceback/error text as primary
// signal") but could not, because nothing captured it (board/HVF 2026-09-13:
// qwen got a content-free retry after a NameError and regressed).
// Captured by teeing `mp_obj_print_exception` through the printer below, so
// the operator console still sees the traceback verbatim.
static char   nexusai_last_exc_text[512];
static size_t nexusai_last_exc_text_len;

// mp_print_t sink: forward to the platform printer, then append to the
// capture buffer.  Silently truncates -- the consumer only needs the head,
// and this runs on the exception path where allocation is unsafe.
static void nexusai_exc_tee_print_strn(void *env, const char *str, size_t len) {
    (void)env;
    mp_plat_print.print_strn(mp_plat_print.data, str, len);
    if (nexusai_last_exc_text_len + 1 >= sizeof(nexusai_last_exc_text)) {
        return;
    }
    size_t room = sizeof(nexusai_last_exc_text) - 1 - nexusai_last_exc_text_len;
    size_t n    = (len < room) ? len : room;
    for (size_t i = 0; i < n; i++) {
        char c = str[i];
        // Fold the traceback onto one line: the consumer is a prompt, and a
        // bare CR/LF would break the single-line feedback field.
        nexusai_last_exc_text[nexusai_last_exc_text_len + i] =
            (c == '\n' || c == '\r' || c == '\t') ? ' ' : c;
    }
    nexusai_last_exc_text_len += n;
    nexusai_last_exc_text[nexusai_last_exc_text_len] = '\0';
}

static void nexusai_clear_last_exc_text(void) {
    nexusai_last_exc_text_len = 0;
    nexusai_last_exc_text[0]  = '\0';
}

// FFI: copy the last captured exception text into out (NUL-terminated,
// bounded by out_cap). Returns the number of bytes written (excluding NUL).
unsigned int nexusai_micropython_last_exc_text(char *out, unsigned int out_cap) {
    if (out == NULL || out_cap == 0) {
        return 0;
    }
    unsigned int i = 0;
    while (nexusai_last_exc_text[i] != '\0' && i < out_cap - 1) {
        out[i] = nexusai_last_exc_text[i];
        i++;
    }
    out[i] = '\0';
    return i;
}

// FFI: copy the last captured exception type name into out (NUL-terminated,
// bounded by out_cap). Returns the number of bytes written (excluding NUL).
unsigned int nexusai_micropython_last_exc_type(char *out, unsigned int out_cap) {
    if (out == NULL || out_cap == 0) {
        return 0;
    }
    unsigned int i = 0;
    while (nexusai_last_exc_type[i] != '\0' && i < out_cap - 1) {
        out[i] = nexusai_last_exc_type[i];
        i++;
    }
    out[i] = '\0';
    return i;
}

// Inner body of an exec() call.  MP_NOINLINE guarantees this runs on its
// own stack frame BELOW the caller's frame, so any pointer-bearing local
// allocated here (nlr_buf, lex, parse_tree, module_fun, callee-saved
// registers spilled by nlr_push) sits at a lower address than the caller's
// `stack_top` marker — i.e. inside the GC's conservative scan window.
// When set, the NEXT exec runs its mp_call_function_0 (the actual execution,
// including any imports it triggers) with the GC collector LOCKED.  The agent
// GUI launch path sets this because it runs the super()-heavy gui.py: with
// MICROPY_GC_ALLOC_THRESHOLD=65536 a collection fires every 64 KiB of
// allocation, and a mid-execution collection here (via the conservative-scan
// miss documented at the exec stack-top block below) frees the live
// code_state / bytecode — the VM's code_state register then holds a stale /
// text-section value and the next opcode fetch dereferences a wild pointer
// (FAR=0x3860692651000408, EC=0x25, in mp_execute_bytecode's super/method
// path).  The 128 MiB heap holds gui.py's construction without ever needing to
// collect, so locking across this one execution is safe; normal collection
// resumes immediately after.
static volatile int nexusai_gc_lock_pending = 0;
void nexusai_set_gc_lock_next_exec(int v) { nexusai_gc_lock_pending = v ? 1 : 0; }

// ─── VM hook bridge (2026-09-29, SVC) ───────────────────────────────────────
// Rust: src/kernel/python.rs nexusai_vm_hook → svc::vm_hook.  Return values
// are svc_policy::HookAction: 0 continue, 1 KeyboardInterrupt, 2 abort.
// Until MICROPY_ENABLE_VM_ABORT is enabled (Task 13) an abort request is
// delivered as another KeyboardInterrupt.
extern int nexusai_vm_hook(unsigned long stack_used_bytes);
static void nexusai_vm_action(int action) {
    if (action == 1) {
        mp_sched_keyboard_interrupt();
    } else if (action == 2) {
        // Budget exhausted and the KeyboardInterrupt was swallowed (or the
        // operator pressed Ctrl-C twice): abort to the top-level exec, which
        // `except BaseException:` cannot catch.
        if (nlr_get_abort() != NULL) {
            mp_sched_vm_abort();
        } else {
            mp_sched_keyboard_interrupt();
        }
    }
}
void nexusai_vm_hook_c(void) {
    nexusai_vm_action(nexusai_vm_hook((unsigned long)mp_stack_usage()));
}

// After a VM abort the longjmp to the top-level nlr buffer bypassed every
// intermediate unwinder: the NexusAI generator-resume pins and the
// gc_auto_collect restore in py/objgenerator.c, gc_lock holders and pystack
// frees.  Restore the invariants the next exec relies on (the pystack cursor
// is also reset at the next outermost exec entry).
static void nexusai_after_vm_abort(void) {
    extern void *nexusai_gen_pins[32];
    extern int nexusai_gen_pin_depth;
    MP_STATE_THREAD(gc_lock_depth) = 0;
    MP_STATE_MEM(gc_auto_collect_enabled) = 1;
    for (int i = 0; i < 32; i++) {
        nexusai_gen_pins[i] = NULL;
    }
    nexusai_gen_pin_depth = 0;
    MP_STATE_THREAD(mp_pending_exception) = MP_OBJ_NULL;
#if MICROPY_ENABLE_PYSTACK
    if (MP_STATE_THREAD(pystack_start) != NULL) {
        MP_STATE_THREAD(pystack_cur) = MP_STATE_THREAD(pystack_start);
    }
#endif
    nexusai_set_last_exc_type(MP_OBJ_NULL);
    nexusai_clear_last_exc_text();
}

// Top-level execs on the stack (file scope since 2026-12-24: the reset below
// is refused while one runs).
static volatile int nexusai_exec_depth = 0;

static MP_NOINLINE int nexusai_micropython_exec_inner(
    const char *src,
    unsigned int src_len,
    mp_parse_input_kind_t input_kind,
    bool is_repl)
{
    nlr_buf_t nlr;
    volatile int gc_was_locked = 0;
    // NexusAI port hardening (pystack hygiene): a top-level exec owns the whole
    // pystack — no Python frame may persist across top-level execs.  An
    // exception that escapes a PRIOR exec longjmps out of mp_execute_bytecode,
    // bypassing the fun_bc_call frees, and leaves pystack_cur elevated; the next
    // exec then stacks code_states above the stale frames (the documented "prior
    // exec leaves MP state that corrupts the next exec's code_state" — cli.rs
    // bg-poll-skip workaround).  Reset the cursor at the OUTERMOST entry so every
    // top-level exec starts clean.  Depth-guarded so a nested exec (none today,
    // but the FFI surface is large) can never reset a live parent's pystack.
#if MICROPY_ENABLE_PYSTACK
    if (nexusai_exec_depth == 0 && MP_STATE_THREAD(pystack_start) != NULL) {
        MP_STATE_THREAD(pystack_cur) = MP_STATE_THREAD(pystack_start);
    }
    nexusai_exec_depth++;
#endif
    int rc;
    if (nlr_push(&nlr) == 0) {
        #if MICROPY_ENABLE_VM_ABORT && MICROPY_ENABLE_PYSTACK
                if (nexusai_exec_depth == 1) {
                    nlr_set_abort(&nlr);
                }
        #endif
        nexusai_gc_canary_check("exec_pre_lex");
        mp_lexer_t     *lex        = mp_lexer_new_from_str_len(
                                         MP_QSTR__lt_stdin_gt_, src, src_len, 0);
        qstr            src_name   = lex->source_name; // capture before mp_parse frees lex
        mp_parse_tree_t parse_tree = mp_parse(lex, input_kind);
        nexusai_gc_canary_check("exec_post_parse");
        mp_obj_t        module_fun = mp_compile(&parse_tree, src_name, is_repl);
        if (nexusai_gc_lock_pending) {
            nexusai_gc_lock_pending = 0;
            gc_lock();
            gc_was_locked = 1;
        }
        mp_call_function_0(module_fun);
        if (gc_was_locked) {
            gc_unlock();
            gc_was_locked = 0;
        }
        nlr_pop();
        #if MICROPY_ENABLE_VM_ABORT && MICROPY_ENABLE_PYSTACK
                if (nexusai_exec_depth == 1) {
                    nlr_set_abort(NULL);
                }
        #endif
        nexusai_set_last_exc_type(MP_OBJ_NULL);
        nexusai_clear_last_exc_text();
        rc = 0;
    } else {
        #if MICROPY_ENABLE_VM_ABORT && MICROPY_ENABLE_PYSTACK
                if (nexusai_exec_depth == 1) {
                    nlr_set_abort(NULL);
                }
        #endif
        // Exception (incl. MemoryError if the lock left no room) longjmp'd here;
        // release the GC lock before handling so it can never leak.
        if (gc_was_locked) {
            gc_unlock();
            gc_was_locked = 0;
        }
        if (nlr.ret_val == NULL) {
            // MICROPY_ENABLE_VM_ABORT: nlr_jump_abort() delivers NULL.
            nexusai_after_vm_abort();
            rc = 2;
        } else if (is_system_exit((mp_obj_t)nlr.ret_val)) {
            nexusai_set_last_exc_type(MP_OBJ_NULL);
            nexusai_clear_last_exc_text();
            rc = 0; // sys.exit() — treat as clean termination
        } else {
            nexusai_set_last_exc_type((mp_obj_t)nlr.ret_val);
            nexusai_clear_last_exc_text();
            mp_print_t tee = { NULL, nexusai_exc_tee_print_strn };
            mp_obj_print_exception(&tee, (mp_obj_t)nlr.ret_val);
            rc = 1;
        }
    }
#if MICROPY_ENABLE_PYSTACK
    nexusai_exec_depth--;
#endif
    return rc;
}

// ─── A fresh interpreter on the same memory (2026-12-24) ────────────────────
// A signed app runs between two resets: nothing an earlier unsigned script
// left behind (patched modules, sys.modules, sys.path, callbacks, a chosen
// random seed) may reach it, and nothing of it may stay.
//
// The list below is complete by construction: it is every writable symbol
// (.data / .bss) of libmicropython.a, `aarch64-elf-nm libmicropython.a`.  A
// new writable static in this port must be added here with its decision.
//
// Cleared by every reset:
//   mp_state_ctx            ALL interpreter state: loaded modules, __main__,
//                           sys.path / sys.argv, qstr pools, pending exception,
//                           scheduler queue, nlr chain, GC tables, pystack
//                           cursor.  Zeroed whole = the state at boot; mp_init
//                           alone leaves e.g. the scheduler queue as it was.
//   nexusai_gen_pins, nexusai_gen_pin_depth   generators being resumed
//   audio_tick_cb, audio_tick_exc             Python callback / kept exception
//   audio_tick_depth, audio_call_active       left set by a VM abort
//   nexusai_gc_lock_pending                   armed for the next exec
//   nexusai_nlr_ring, nexusai_prot_ring (+ _i) hold pointers into qstr pools
//   nexusai_last_exc_type / _text (+ _len)    text of a script's exception
//   nx_native_buf, nxui_big / _a / _b / _c, nxui_dirty_buf,
//   barcode_modules, barcode_text             results of natives (may be PHI)
//   yasmarang_* (extmod/modrandom.c)          reseeded: the module seeds once
//                           per boot (`seeded`), so a script's random.seed(1)
//                           would fix the numbers of every later app
// Kept, on purpose:
//   gc_heap_ptr, pystack_ptr   the memory itself, reused
//   mp_initialized             stays 1 (0 only while the reset works)
//   nexusai_exec_depth         0 here, or the reset is refused
//   gc_guard_lo / _hi          always NULL since 2026-06-03, not heap memory
//   gc_canary_reports, reported*   "print this at most n times" counters
//   vm_hook_divisor, steps     loop counters for the VM hook
//   mp_sys_executable_obj      the constant empty string of a stock module
//   seeded                     see yasmarang_*
// Modules written in C are not on the list because they cannot be patched:
// their dicts are const tables (`is_fixed`), a store raises AttributeError.
//
// Memory of the old heap is not overwritten here (nexusai_micropython_wipe
// does that); it is unreachable, the new allocation table is empty.

extern const mp_obj_module_t mp_module_random;

static void nexusai_mp_drop_statics(void) {
    extern void *nexusai_gen_pins[32];
    extern int nexusai_gen_pin_depth;
    memset(nexusai_gen_pins, 0, sizeof(void *) * 32);
    nexusai_gen_pin_depth = 0;
    audio_tick_cb = MP_OBJ_NULL;
    audio_tick_exc = MP_OBJ_NULL;
    audio_tick_depth = 0;
    audio_call_active = 0;
    nexusai_gc_lock_pending = 0;
    memset(nexusai_nlr_ring, 0, sizeof(nexusai_nlr_ring));
    nexusai_nlr_ring_i = 0;
    memset(nexusai_prot_ring, 0, sizeof(nexusai_prot_ring));
    nexusai_prot_ring_i = 0;
    memset(nexusai_last_exc_type, 0, sizeof(nexusai_last_exc_type));
    memset(nexusai_last_exc_text, 0, sizeof(nexusai_last_exc_text));
    nexusai_last_exc_text_len = 0;
    memset(&nx_native_buf, 0, sizeof(nx_native_buf));
    memset(nxui_big, 0, sizeof(nxui_big));
    memset(nxui_a, 0, sizeof(nxui_a));
    memset(nxui_b, 0, sizeof(nxui_b));
    memset(nxui_c, 0, sizeof(nxui_c));
    memset(nxui_dirty_buf, 0, sizeof(nxui_dirty_buf));
    memset(barcode_modules, 0, sizeof(barcode_modules));
    memset(barcode_text, 0, sizeof(barcode_text));
    nexusai_pdf_drop(); // the kernel's copy of a PDF's text
    memset(&mp_state_ctx, 0, sizeof(mp_state_ctx));
}

static MP_NOINLINE int nexusai_mp_restart(bool wipe) {
    if (!mp_initialized) {
        return nexusai_micropython_init();
    }
    if (nexusai_exec_depth != 0) {
        return 0; // a script is on the stack: its frames are in this memory
    }
    mp_deinit();
    mp_initialized = 0;
    nexusai_mp_drop_statics();
    if (wipe) {
        memset(gc_heap_ptr, 0, MICROPY_GC_HEAP_SIZE);
        memset(pystack_ptr, 0, MICROPY_PYSTACK_SIZE);
        // The compiler must not drop the stores as dead.
        __asm__ volatile("" : : "r"(gc_heap_ptr), "r"(pystack_ptr) : "memory");
    }
    gc_init(gc_heap_ptr, gc_heap_ptr + MICROPY_GC_HEAP_SIZE);
    mp_stack_ctrl_init();
    mp_init();
    mp_pystack_init(pystack_ptr, pystack_ptr + MICROPY_PYSTACK_SIZE);
    nlr_buf_t nlr;
    if (nlr_push(&nlr) == 0) {
        mp_call_function_0(mp_load_attr(MP_OBJ_FROM_PTR(&mp_module_random), MP_QSTR_seed));
        nlr_pop();
    } else {
        return 0; // not ready: mp_initialized stays 0, every exec refuses
    }
    mp_initialized = 1;
    return 1;
}

// 1 = a fresh interpreter is ready.  0 = refused (a script is running) or the
// heap could not be allocated.
int nexusai_micropython_reset(void) {
    return nexusai_mp_restart(false);
}

// The same, with the whole heap and Python stack overwritten first, so that
// no patient data an app read stays in memory.
int nexusai_micropython_wipe(void) {
    return nexusai_mp_restart(true);
}

// How often `needle` stands in the memory the interpreter owns (heap, Python
// stack, native buffers).  Only the test verb `fault inject python-find` calls it.
unsigned int nexusai_micropython_find(const unsigned char *needle, unsigned int len) {
    const struct { const void *p; size_t n; } area[] = {
        { gc_heap_ptr, MICROPY_GC_HEAP_SIZE },
        { pystack_ptr, MICROPY_PYSTACK_SIZE },
        { &nx_native_buf, sizeof(nx_native_buf) },
        { nexusai_last_exc_text, sizeof(nexusai_last_exc_text) },
    };
    unsigned int hits = 0;
    for (size_t a = 0; a < MP_ARRAY_SIZE(area); a++) {
        const unsigned char *p = area[a].p;
        if (p == NULL || len == 0 || len > area[a].n) {
            continue;
        }
        for (size_t i = 0; i + len <= area[a].n; i++) {
            if (p[i] == needle[0] && memcmp(p + i, needle, len) == 0) {
                hits++;
            }
        }
    }
    return hits;
}

// Execute a UTF-8 Python source string.
// Returns 0 on success, 1 if a Python exception was raised, -1 if not initialized.
//
// GC stack-top discipline:
//   The boot init in `nexusai_micropython_init()` pins `stack_top` to the
//   boot kernel stack.  Later calls to exec() run on a different task
//   stack (e.g. the foreground GUI loop), so we must re-anchor `stack_top`
//   into the current frame BEFORE allocating any GC-pointer-bearing locals.
//
//   A naive fix (calling `mp_stack_ctrl_init()` at entry) is wrong: that
//   function sets top to a local in its own frame, then returns and frees
//   it.  After the return, `stack_top` lands BELOW the caller's `nlr_buf`,
//   so the GC scan [&regs, stack_top) excludes nlr_buf and the exec
//   function's other locals.  Their Python references then look unreachable
//   and the GC frees them mid-execution; the next opcode fetch reads back
//   either -1 (freelist sentinel) or a bit pattern from whatever was
//   re-allocated into the slot (e.g. 0x0080008000800080 from a 16-bit
//   pixel-fill in the same heap block).
//
//   The fix: keep the marker as a local in THIS function, and put the
//   heavy work in a noinline inner frame BELOW the marker.
//
// Recursion guard:
//   Each exec also arms mp_stack_set_limit() relative to the same marker, so
//   MP_STACK_CHECK() (enabled via MICROPY_STACK_CHECK in mpconfigport.h) raises
//   a clean `RuntimeError: maximum recursion depth exceeded` once a call chain
//   grows NEXUSAI_MP_RECURSION_LIMIT_BYTES below the anchor.  1 MiB ≈ ~1700
//   nested Python calls — an order of magnitude above any legitimate program
//   (Python convention is ~1000 frames; gui.py widget construction nests only a
//   handful deep via super().__init__()) yet far below Core 0's multi-MiB
//   boot-stack headroom, so the guard never clips valid code but stops runaway
//   recursion long before it can grow the stack into the guard page / the SMP
//   secondary-core stack slices and corrupt VM state (the observed code_state→
//   .text clobber: mp_execute_bytecode fetches an opcode from a wild ip,
//   FAR=0x3860692651000408, EC=0x25).
#if MICROPY_STACK_CHECK
#define NEXUSAI_MP_RECURSION_LIMIT_BYTES (1024UL * 1024)
#endif
int nexusai_micropython_exec(const char *src, unsigned int src_len) {
    if (!mp_initialized) return -1;
    volatile char stack_top_marker;
    mp_stack_set_top((void *)&stack_top_marker);
#if MICROPY_STACK_CHECK
    // Arm the recursion guard relative to this exec's stack-top anchor.
    mp_stack_set_limit(NEXUSAI_MP_RECURSION_LIMIT_BYTES);
#endif
    return nexusai_micropython_exec_inner(
        src, src_len, MP_PARSE_FILE_INPUT, false);
}

// Execute a single non-REPL statement from inline CLI input.
// Uses MP_PARSE_SINGLE_INPUT so one-line `python -c ...` commands follow the
// same stable parser path as the REPL, but keeps is_repl=false so bare
// expressions do not auto-print.
int nexusai_micropython_exec_single(const char *src, unsigned int src_len) {
    if (!mp_initialized) return -1;
    // See nexusai_micropython_exec() for the stack-top discipline rationale.
    volatile char stack_top_marker;
    mp_stack_set_top((void *)&stack_top_marker);
#if MICROPY_STACK_CHECK
    // Arm the recursion guard relative to this exec's stack-top anchor.
    mp_stack_set_limit(NEXUSAI_MP_RECURSION_LIMIT_BYTES);
#endif
    return nexusai_micropython_exec_inner(
        src, src_len, MP_PARSE_SINGLE_INPUT, false);
}

// Execute a single interactive REPL statement.
// Uses MP_PARSE_SINGLE_INPUT + is_repl=true so expression values auto-print.
int nexusai_micropython_exec_repl(const char *src, unsigned int src_len) {
    if (!mp_initialized) return -1;
    // See nexusai_micropython_exec() for the stack-top discipline rationale.
    volatile char stack_top_marker;
    mp_stack_set_top((void *)&stack_top_marker);
#if MICROPY_STACK_CHECK
    // Arm the recursion guard relative to this exec's stack-top anchor.
    mp_stack_set_limit(NEXUSAI_MP_RECURSION_LIMIT_BYTES);
#endif
    return nexusai_micropython_exec_inner(
        src, src_len, MP_PARSE_SINGLE_INPUT, true);
}

// Execute an accumulated multi-line REPL block (def/class/for/...).
// MP_PARSE_FILE_INPUT + is_repl=false: block output comes from explicit
// prints, matching CPython REPL behaviour for compound statements.
// Added 2026-10-22 for the multiline console REPL: SINGLE_INPUT rejects
// compound statements (`def f():` alone is a SyntaxError there), so the
// block accumulator in cli.rs/repl_block.rs submits the joined lines here.
int nexusai_micropython_exec_repl_block(const char *src, unsigned int src_len) {
    if (!mp_initialized) return -1;
    // See nexusai_micropython_exec() for the stack-top discipline rationale.
    volatile char stack_top_marker;
    mp_stack_set_top((void *)&stack_top_marker);
#if MICROPY_STACK_CHECK
    // Arm the recursion guard relative to this exec's stack-top anchor.
    mp_stack_set_limit(NEXUSAI_MP_RECURSION_LIMIT_BYTES);
#endif
    return nexusai_micropython_exec_inner(
        src, src_len, MP_PARSE_FILE_INPUT, false);
}

// Tab-complete a REPL prefix using MicroPython's live namespace.
// Returns:
//   0  — no completions found
//  -1  — multiple completions (already printed to UART via mp_plat_print)
//  >0  — single common suffix found; *out_suffix points to it (NOT null-terminated),
//         return value is its length
static MP_NOINLINE size_t nexusai_micropython_complete_inner(
    const char *str, unsigned int len, const char **out_suffix)
{
    return mp_repl_autocomplete(str, (size_t)len, &mp_plat_print, out_suffix);
}

int nexusai_micropython_complete(const char *str, unsigned int len,
                                const char **out_suffix) {
    if (!mp_initialized) return 0;
    // See nexusai_micropython_exec() for the stack-top discipline rationale.
    // Autocomplete walks the live namespace and may allocate; the marker
    // must dominate any pointer-bearing local in the inner frame.
    volatile char stack_top_marker;
    mp_stack_set_top((void *)&stack_top_marker);
#if MICROPY_STACK_CHECK
    // Arm the recursion guard relative to this exec's stack-top anchor.
    mp_stack_set_limit(NEXUSAI_MP_RECURSION_LIMIT_BYTES);
#endif
    size_t result = nexusai_micropython_complete_inner(str, len, out_suffix);
    if (result == 0) {
        return 0;
    } else if (result == (size_t)(-1)) {
        return -1;  /* many matches already printed */
    } else {
        return (int)result;
    }
}
