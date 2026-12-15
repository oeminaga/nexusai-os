#pragma once
/* Minimal errno.h — MICROPY_USE_INTERNAL_ERRNO=1 means MicroPython maps its own
 * MP_ENOENT etc. and never calls the real errno. We only need the constants. */

#define EPERM    1
#define ENOENT   2
#define EIO      5
#define ENXIO    6
#define EBADF    9
#define EAGAIN   11
#define ENOMEM   12
#define EACCES   13
#define EFAULT   14
#define EBUSY    16
#define EEXIST   17
#define ENODEV   19
#define ENOTDIR  20
#define EISDIR   21
#define EINVAL   22
#define ENFILE   23
#define EMFILE   24
#define ENOSPC   28
#define ESPIPE   29
#define EROFS    30
#define EPIPE    32
#define ERANGE   34
#define ENOSYS   38
#define ENOTSUP  95
#define ETIMEDOUT 110
#define ENOBUFS  105

extern int errno;
