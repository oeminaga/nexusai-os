#pragma once
/* Minimal math.h.  The `math` module (2026-12-22) calls the float functions;
 * they come from Rust's compiler_builtins, the rest from lib/libm (see the
 * port Makefile). */

typedef float  float_t;
typedef double double_t;

/* newlib names used by MicroPython's lib/libm (fdlibm.h). */
typedef unsigned char __uint8_t;
typedef int           __int32_t;
typedef unsigned int  __uint32_t;

double sqrt(double x);
double fabs(double x);
double floor(double x);
double ceil(double x);
double round(double x);
double pow(double x, double y);
double log(double x);
double log2(double x);
double log10(double x);
double exp(double x);
double sin(double x);
double cos(double x);
double tan(double x);
double asin(double x);
double acos(double x);
double atan(double x);
double atan2(double y, double x);
double fmod(double x, double y);
double modf(double x, double *iptr);
double copysign(double x, double y);
int    isnan(double x);
int    isinf(double x);
int    isfinite(double x);

/* In GCC, signbit/isnan/isinf/isfinite are compiler built-ins.
 * Map them to __builtin_* so they work without a full libc. */
#ifndef signbit
#  define signbit(x)   __builtin_signbit(x)
#endif
#ifndef isinf
#  define isinf(x)     __builtin_isinf(x)
#endif
#ifndef isnan
#  define isnan(x)     __builtin_isnan(x)
#endif
#ifndef isfinite
#  define isfinite(x)  __builtin_isfinite(x)
#endif

float  sqrtf(float x);
float  fabsf(float x);
float  floorf(float x);
float  ceilf(float x);
float  roundf(float x);
float  powf(float x, float y);
float  logf(float x);
float  log2f(float x);
float  expf(float x);
float  sinf(float x);
float  cosf(float x);
float  tanf(float x);
float  asinf(float x);
float  acosf(float x);
float  atanf(float x);
float  atan2f(float y, float x);
float  fmodf(float x, float y);
float  copysignf(float x, float y);
int    isnanf(float x);
float  nanf(const char *tagp);
double nan(const char *tagp);
float  nearbyintf(float x);
double nearbyint(double x);
float  truncf(float x);
float  log10f(float x);
float  log1pf(float x);
float  expm1f(float x);
float  sinhf(float x);
float  coshf(float x);
float  tanhf(float x);
float  asinhf(float x);
float  acoshf(float x);
float  atanhf(float x);
float  erff(float x);
float  erfcf(float x);
float  tgammaf(float x);
float  lgammaf(float x);
float  frexpf(float x, int *exp);
float  ldexpf(float x, int exp);
float  modff(float x, float *iptr);
double trunc(double x);

#define INFINITY  (1.0f / 0.0f)
#define NAN       (0.0f / 0.0f)
#define HUGE_VAL  ((double)INFINITY)
#define HUGE_VALF ((float)INFINITY)
#define M_PI      3.14159265358979323846
#define M_E       2.71828182845904523536
