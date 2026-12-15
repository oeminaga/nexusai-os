#include <string.h>

#include "py/mpconfig.h"
#include "py/obj.h"
#include "py/gc.h"
#include "py/stackctrl.h"
#include "mphalport.h"
#include "shared/runtime/gchelper.h"

// ─── UART output ─────────────────────────────────────────────────────────────

mp_uint_t mp_hal_stdout_tx_strn(const char *str, size_t len) {
    for (size_t i = 0; i < len; i++) {
        if (str[i] == '\n') {
            nexusai_uart_write_bytes("\r\n", 2);
        } else {
            nexusai_uart_write_bytes(&str[i], 1);
        }
    }
    return (mp_uint_t)len;
}

void mp_hal_stdout_tx_strn_cooked(const char *str, size_t len) {
    // Translate bare \n to \r\n for serial terminals
    for (size_t i = 0; i < len; i++) {
        if (str[i] == '\n') {
            mp_hal_stdout_tx_strn("\r\n", 2);
        } else {
            mp_hal_stdout_tx_strn(&str[i], 1);
        }
    }
}

// ─── REPL input ──────────────────────────────────────────────────────────────

int mp_hal_stdin_rx_chr(void) {
    return (int)nexusai_uart_read_byte();
}

// ─── readline for input() builtin ───────────────────────────────────────────
// Reads one line from UART into `vstr`, printing `prompt` first.
// Returns 0 on newline, 3 (CHAR_CTRL_C) on ^C, 4 (CHAR_CTRL_D) on ^D.
int nexusai_mp_readline(vstr_t *vstr, const char *prompt) {
    if (prompt && *prompt) {
        mp_hal_stdout_tx_strn(prompt, strlen(prompt));
    }
    for (;;) {
        int c = mp_hal_stdin_rx_chr();
        if (c == '\r' || c == '\n') {
            // Echo newline so the cursor moves to the next line.
            mp_hal_stdout_tx_strn("\r\n", 2);
            return 0;
        }
        if (c == 3) { // Ctrl-C
            mp_hal_stdout_tx_strn("^C\r\n", 4);
            return 3;
        }
        if (c == 4) { // Ctrl-D
            mp_hal_stdout_tx_strn("^D\r\n", 4);
            return 4;
        }
        if (c == 0x7f || c == 0x08) { // backspace / DEL
            if (vstr->len > 0) {
                vstr->len--;
                // Erase the last character on the terminal.
                mp_hal_stdout_tx_strn("\x08 \x08", 3);
            }
            continue;
        }
        // Echo printable characters.
        if (c >= 0x20 && c < 0x7f) {
            char ch = (char)c;
            mp_hal_stdout_tx_strn(&ch, 1);
        }
        vstr_add_byte(vstr, (byte)c);
    }
}

// ─── GC collect ───────────────────────────────────────────────────────────────

// Explicit GC roots for generators currently executing a resume step (see
// objgenerator.c).  The conservative regs+stack scan has been observed to
// miss register-held generator references across deep recursion on this
// bare-metal AArch64 port — the sweep then frees the live generator and its
// embedded code_state, and the freelist link written at block offset 0
// lands in code_state->fun_bc (observed on-board as fun_bc pointing INTO
// mp_state_ctx).  Pinning in-flight generators here makes their liveness
// independent of scan quality.
void *nexusai_gen_pins[32];
int nexusai_gen_pin_depth = 0;

void gc_collect(void) {
    gc_collect_start();
    gc_helper_collect_regs_and_stack();
    gc_collect_root((void **)nexusai_gen_pins,
                    sizeof(nexusai_gen_pins) / sizeof(nexusai_gen_pins[0]));
    gc_collect_end();
}
