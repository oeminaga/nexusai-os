#pragma once
/* Minimal stdlib.h — malloc/free are provided by nexusai_mp.c shims */
#include <stddef.h>

void *malloc(size_t size);
void  free(void *ptr);
void *realloc(void *ptr, size_t size);
void *calloc(size_t nmemb, size_t size);

void  abort(void) __attribute__((noreturn));
void  exit(int status) __attribute__((noreturn));

int   abs(int x);
long  labs(long x);
long  strtol(const char *s, char **end, int base);
unsigned long strtoul(const char *s, char **end, int base);
double strtod(const char *s, char **end);
int   atoi(const char *s);
long  atol(const char *s);
double atof(const char *s);

int   rand(void);
void  srand(unsigned int seed);

#define EXIT_SUCCESS 0
#define EXIT_FAILURE 1
#define RAND_MAX     0x7fffffff
