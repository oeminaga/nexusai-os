#pragma once

#include <stdint.h>
#include "py/mpconfig.h"

// ─── Rust callbacks (defined in src/kernel/python.rs) ────────────────────────
// Called by the HAL to write to the kernel UART.
extern void nexusai_uart_write_bytes(const char *buf, unsigned int len);
// Called by the HAL for blocking REPL input.
extern unsigned char nexusai_uart_read_byte(void);

// ─── Inline HAL stubs ────────────────────────────────────────────────────────

// Read the AArch64 virtual counter and convert to milliseconds.
// cntfrq_el0 gives the counter frequency (Hz); cntvct_el0 is the tick count.
// We compute ms = cnt / (freq / 1000) to avoid 64-bit overflow.
static inline mp_uint_t mp_hal_ticks_ms(void) {
    uint64_t cnt, freq;
    __asm__ volatile("mrs %0, cntvct_el0" : "=r"(cnt));
    __asm__ volatile("mrs %0, cntfrq_el0" : "=r"(freq));
    uint64_t div = freq / 1000u;
    if (div == 0u) return (mp_uint_t)cnt;
    return (mp_uint_t)(cnt / div);
}

static inline void mp_hal_delay_ms(mp_uint_t ms)    { (void)ms; }
static inline void mp_hal_delay_us(mp_uint_t us)    { (void)us; }

// ─── readline (required by input() builtin) ──────────────────────────────────
// Forward-declared here; implemented in mphalport.c.
// Must be declared before py/misc.h pulls in modbuiltins.c expectations.
#include "py/misc.h"  // for vstr_t
int nexusai_mp_readline(vstr_t *vstr, const char *prompt);
#define mp_hal_readline nexusai_mp_readline

// 2026-09-29 (SVC): MICROPY_KBD_EXCEPTION enables micropython.kbd_intr(),
// which calls this.  Ctrl-C is detected by the Rust VM hook
// (src/kernel/svc.rs poll_uart_ctrl_c), not by a HAL RX interrupt, so the
// configurable interrupt character is accepted and ignored.
static inline void mp_hal_set_interrupt_char(int c) {
    (void)c;
}
