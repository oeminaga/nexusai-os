#pragma once
/* Minimal stdio.h for bare-metal MicroPython.
 * MICROPY_USE_INTERNAL_PRINTF=1 means MicroPython never calls the real printf.
 * We only need the type declarations to satisfy includes. */
#include <stdarg.h>
#include <stddef.h>

typedef struct _FILE FILE;
#define stdin  ((FILE *)0)
#define stdout ((FILE *)1)
#define stderr ((FILE *)2)

#define EOF (-1)

/* Only declare — never linked; MicroPython routes output via mp_hal_stdout_tx_strn */
int printf(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
int fprintf(FILE *f, const char *fmt, ...) __attribute__((format(printf, 2, 3)));
int sprintf(char *buf, const char *fmt, ...) __attribute__((format(printf, 2, 3)));
int snprintf(char *buf, size_t n, const char *fmt, ...) __attribute__((format(printf, 3, 4)));
int vprintf(const char *fmt, va_list ap);
int vfprintf(FILE *f, const char *fmt, va_list ap);
int vsprintf(char *buf, const char *fmt, va_list ap);
int vsnprintf(char *buf, size_t n, const char *fmt, va_list ap);
int fputs(const char *s, FILE *f);
int fputc(int c, FILE *f);
int fflush(FILE *f);
