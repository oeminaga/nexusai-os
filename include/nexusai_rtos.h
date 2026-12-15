/* NexusAI OS freestanding AArch64 RTOS ABI, GPL-2.0-only. */
#ifndef NEXUSAI_RTOS_H
#define NEXUSAI_RTOS_H

#include <stdint.h>

#define NX_WAIT_FOREVER UINT64_MAX
#define NX_EPERM (-1)
#define NX_EAGAIN (-11)
#define NX_EINVAL (-22)
#define NX_EDEADLK (-35)
#define NX_ETIMEDOUT (-110)

static inline int64_t nx_svc6(uint64_t number, uint64_t a0, uint64_t a1,
                              uint64_t a2, uint64_t a3, uint64_t a4,
                              uint64_t a5) {
    register uint64_t x0 __asm__("x0") = a0;
    register uint64_t x1 __asm__("x1") = a1;
    register uint64_t x2 __asm__("x2") = a2;
    register uint64_t x3 __asm__("x3") = a3;
    register uint64_t x4 __asm__("x4") = a4;
    register uint64_t x5 __asm__("x5") = a5;
    register uint64_t x8 __asm__("x8") = number;
    __asm__ volatile("svc #0"
                     : "+r"(x0)
                     : "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5), "r"(x8)
                     : "memory", "cc");
    return (int64_t)x0;
}

static inline int64_t nx_write(uint64_t fd, const void *data, uint64_t len) {
    return nx_svc6(1, fd, (uint64_t)data, len, 0, 0, 0);
}

__attribute__((noreturn)) static inline void nx_exit(int64_t status) {
    (void)nx_svc6(0, (uint64_t)status, 0, 0, 0, 0, 0);
    __builtin_unreachable();
}

static inline int64_t nx_getpid(void) { return nx_svc6(7, 0, 0, 0, 0, 0, 0); }
static inline int64_t nx_yield(void) { return nx_svc6(8, 0, 0, 0, 0, 0, 0); }
static inline int64_t nx_task_priority(uint16_t pid, uint8_t priority) {
    return nx_svc6(400, pid, priority, 0, 0, 0, 0);
}
static inline int64_t nx_queue_create(uint64_t capacity) {
    return nx_svc6(401, capacity, 0, 0, 0, 0, 0);
}
static inline int64_t nx_queue_send(uint8_t queue, uint32_t value,
                                    uint64_t timeout) {
    return nx_svc6(402, queue, value, timeout, 0, 0, 0);
}
static inline int64_t nx_queue_receive(uint8_t queue, uint64_t timeout) {
    return nx_svc6(403, queue, timeout, 0, 0, 0, 0);
}
static inline int64_t nx_notify(uint16_t pid, uint32_t bits, uint32_t value) {
    return nx_svc6(404, pid, bits, value, 0, 0, 0);
}
static inline int64_t nx_notify_wait(uint32_t clear_bits, uint64_t timeout) {
    return nx_svc6(405, clear_bits, timeout, 0, 0, 0, 0);
}
static inline int64_t nx_mutex_create(void) { return nx_svc6(406, 0, 0, 0, 0, 0, 0); }
static inline int64_t nx_mutex_lock(uint8_t mutex, uint64_t timeout) {
    return nx_svc6(407, mutex, timeout, 0, 0, 0, 0);
}
static inline int64_t nx_mutex_unlock(uint8_t mutex) {
    return nx_svc6(408, mutex, 0, 0, 0, 0, 0);
}
static inline int64_t nx_semaphore_create(uint32_t initial, uint32_t maximum) {
    return nx_svc6(409, initial, maximum, 0, 0, 0, 0);
}
static inline int64_t nx_semaphore_take(uint8_t semaphore, uint64_t timeout) {
    return nx_svc6(410, semaphore, timeout, 0, 0, 0, 0);
}
static inline int64_t nx_semaphore_give(uint8_t semaphore) {
    return nx_svc6(411, semaphore, 0, 0, 0, 0, 0);
}
static inline int64_t nx_timer_create(uint32_t bits, uint32_t value) {
    return nx_svc6(412, bits, value, 0, 0, 0, 0);
}
static inline int64_t nx_timer_start(uint8_t timer, uint64_t delay,
                                     uint64_t period) {
    return nx_svc6(413, timer, delay, period, 0, 0, 0);
}
static inline int64_t nx_timer_stop(uint8_t timer) {
    return nx_svc6(414, timer, 0, 0, 0, 0, 0);
}
static inline int64_t nx_sleep(uint64_t ticks) {
    return nx_svc6(415, ticks, 0, 0, 0, 0, 0);
}
static inline int64_t nx_waitpid(uint16_t pid, uint64_t timeout) {
    return nx_svc6(416, pid, timeout, 0, 0, 0, 0);
}

typedef struct {
    uint64_t bus_ptr;
    uint64_t bus_len;
    uint32_t address;
    uint32_t reserved;
    uint64_t write_ptr;
    uint64_t write_len;
    uint64_t read_ptr;
    uint64_t read_len;
} nx_i2c_request;

static inline int64_t nx_i2c_xfer(const nx_i2c_request *request) {
    return nx_svc6(417, (uint64_t)request, 0, 0, 0, 0, 0);
}

#endif
