/* SPDX-License-Identifier: MIT
 * Copyright (c) 2026 AI VOBIS LLC and Okyaz Eminaga
 */
/*
 * example_oximeter.c - a complete NXSS sensor built on nxss_sensor.h.
 *
 * It runs on a PC with the host on stdin/stdout so it can be checked without
 * hardware:
 *     cc -O2 -o example_oximeter example_oximeter.c
 *     python3 tools/nxss_check.py --exec ./example_oximeter
 * Add -DNXSS_BINARY to build the same sensor in the binary wire form.
 *
 * On a microcontroller, replace the three marked places: how bytes are
 * written, how bytes are read, and where the measurements come from.  The
 * numbers here are constants and a triangle wave on purpose.
 */
#include <poll.h>
#include <time.h>
#include <unistd.h>

#include "nxss_sensor.h"

enum { CH_SPO2 = 0, CH_PR = 1, CH_PLETH = 2 };

static const struct nxss_channel CHANNELS[] = {
    {CH_SPO2, "spo2", "%", 0, 0, NXSS_NUMERIC},
    {CH_PR, "pr", "bpm", 0, 0, NXSS_NUMERIC},
    /* raw 0..1000 = 0..1 a.u., 100 Hz */
    {CH_PLETH, "pleth", "a.u.", -3, 100, NXSS_WAVE},
};

/* (1) how bytes go to the host: your UART or USB CDC write */
static void write_bytes(const uint8_t *b, size_t n, void *ctx)
{
    (void)ctx;
    (void)!write(STDOUT_FILENO, b, n);
}

static long now_ms(void)
{
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return t.tv_sec * 1000L + t.tv_nsec / 1000000L;
}

int main(void)
{
    struct nxss s;
    long next = now_ms(), tick = 0;
    unsigned sample = 0;

    nxss_init(&s, write_bytes, NULL, "Example", "Oximeter", "EX-0001", CHANNELS,
              sizeof CHANNELS / sizeof CHANNELS[0]);

    for (;;) {
        /* (2) how bytes come from the host: your UART receive */
        struct pollfd p = {STDIN_FILENO, POLLIN, 0};
        if (poll(&p, 1, 10) > 0) {
            uint8_t b;
            ssize_t n = read(STDIN_FILENO, &b, 1);
            if (n == 0)
                return 0; /* host gone */
            if (n == 1 && nxss_rx_byte(&s, b)) {
                /* streaming just started: say what every channel is doing */
                nxss_status(&s, CH_SPO2, NXSS_OK);
                nxss_status(&s, CH_PR, NXSS_OK);
                nxss_status(&s, CH_PLETH, NXSS_OK);
            }
        }
        if (now_ms() < next)
            continue;
        next += 100;
        tick++;
        if (!nxss_streaming(&s))
            continue;

        /* (3) the measurements.  Only what was really measured. */
        int32_t batch[10]; /* 100 ms at 100 Hz */
        for (int i = 0; i < 10; i++, sample++) {
            unsigned ph = sample % 100;
            batch[i] = (int32_t)((ph < 50 ? ph : 100 - ph) * 20);
        }
        nxss_values(&s, CH_PLETH, batch, 10);
        if (tick % 10 == 0) {
            nxss_value(&s, CH_SPO2, 97);
            nxss_value(&s, CH_PR, 72);
        }
    }
}
