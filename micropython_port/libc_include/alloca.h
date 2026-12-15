#pragma once
/* Minimal alloca stub for bare-metal AArch64 GCC.
 * GCC provides __builtin_alloca as a built-in function; map alloca to it. */
#ifndef alloca
#  define alloca(size) __builtin_alloca(size)
#endif
