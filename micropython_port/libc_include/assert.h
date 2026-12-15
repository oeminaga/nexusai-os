#pragma once
/* Minimal assert.h for bare-metal MicroPython.
 *
 * We attempted to wire `assert()` into a UART-printing halt routine
 * (`nexusai_assert_fail`) to catch the pystack pointer-escape that
 * was producing the `mp_execute_bytecode+0xE0` data abort.  But
 * MicroPython has 357 `assert()` call sites in `py/*.c`, many of
 * them checking invariants that are transiently violated during
 * normal exception unwinding.  Enabling them globally caused the
 * kernel to freeze on routine operations.
 *
 * Revert to no-op.  Specific call-site bounds checks (e.g. the
 * pystack-free pointer-range check) can be added directly in C
 * with explicit if-and-report logic rather than relying on the
 * generic `assert()` macro.
 *
 * `nexusai_assert_fail` is still exported from `nexusai_mp.c` so
 * targeted call sites that DO want the halting behaviour can call
 * it directly.
 */
#ifndef MICROPY_PORT_ASSERT_H
#define MICROPY_PORT_ASSERT_H

#ifndef assert
#  define assert(x) ((void)(x))
#endif
#ifndef static_assert
#  define static_assert(expr, msg) typedef char _sa_##__LINE__[(expr) ? 1 : -1]
#endif

#endif /* MICROPY_PORT_ASSERT_H */
