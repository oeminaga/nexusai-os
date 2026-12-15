/* SPDX-License-Identifier: MIT
 * Copyright (c) 2026 AI VOBIS LLC and Okyaz Eminaga
 */
/*
 * nxss_sensor.h - NXSS 1 sensor side in one header.
 *
 * Text form by default (checksummed ASCII lines, readable on a terminal).
 * Define NXSS_BINARY before including this file for the binary form
 * (frames with CRC-32C): same API, same behaviour, stronger check.  Use
 * text to bring a sensor up and binary for a product.
 *
 * Drop this file into a sensor's firmware to make it plug and play with
 * NexusAI OS.  No dependencies beyond <stdint.h>, <stddef.h>, <string.h>
 * and <stdio.h> (snprintf); no heap; works on a small microcontroller.
 *
 * Standard: docs/architecture/nxss-sensor-protocol.md (NXSS 1).
 * Checked by: tools/nxss_check.py (make test-nxss-kit).
 *
 * Use:
 *   1. Fill a table of nxss_channel (catalog input id, unit, scale, rate).
 *   2. nxss_init() with a function that writes bytes to your UART / USB CDC.
 *   3. Call nxss_rx_byte() for every byte received from the host.
 *   4. While nxss_streaming(): report nxss_status() on every change and
 *      nxss_value() / nxss_values() for what you MEASURED.
 *
 * The two rules that matter most:
 *   - Never send a value you did not measure.  No finger, warming up, out
 *     of range: send nxss_status() with the reason and no value.
 *   - Send at least one message per second while streaming (a status is
 *     enough), or the host shows "no data".
 */
#ifndef NXSS_SENSOR_H
#define NXSS_SENSOR_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#define NXSS_VERSION 1
#define NXSS_MAX_LINE 512
/* Binary form: largest payload this sensor sends.  Raise it for a sensor
 * with many channels or long wave batches (the protocol allows 1024). */
#ifndef NXSS_MAX_PAYLOAD
#define NXSS_MAX_PAYLOAD 320
#endif

enum nxss_kind { NXSS_NUMERIC = 0, NXSS_GROUP = 1, NXSS_WAVE = 2 };

enum nxss_status_code {
    NXSS_OK = 0,
    NXSS_NOT_READY = 1,
    NXSS_NO_CONTACT = 2,
    NXSS_OUT_OF_RANGE = 3,
    NXSS_LOW_BATTERY = 4,
    NXSS_SELF_TEST_FAILED = 5,
};

struct nxss_channel {
    uint8_t channel;  /* your own number, unique */
    const char *id;   /* catalog input id, e.g. "spo2" */
    const char *unit; /* MUST equal the catalog unit, e.g. "%" */
    int8_t scale_exp; /* value = raw * 10^scale_exp, -6..6 */
    uint16_t rate_hz; /* waves: the catalog rate; otherwise 0 */
    uint8_t kind;     /* enum nxss_kind; MUST equal the catalog kind */
};

typedef void (*nxss_write_fn)(const uint8_t *bytes, size_t len, void *ctx);

struct nxss {
    nxss_write_fn write;
    void *ctx;
    const char *vendor, *model, *serial; /* no commas */
    const struct nxss_channel *channels;
    size_t channel_count;
    int streaming;
    uint32_t now_ms; /* optional: your clock, sent with binary data */
    uint8_t seq;
    /* receive state: text = bytes after a '$'; binary = frame bytes */
    char rx[32];
    size_t rx_len;
    int rx_open;
};

#ifndef NXSS_BINARY
static void nxss__line(struct nxss *s, const char *body)
{
    char out[NXSS_MAX_LINE + 8];
    uint8_t x = 0;
    size_t n = strlen(body);
    if (n > NXSS_MAX_LINE)
        return;
    for (size_t i = 0; i < n; i++)
        x ^= (uint8_t)body[i];
    int len = snprintf(out, sizeof out, "$%s*%02X\r\n", body, x);
    if (len > 0)
        s->write((const uint8_t *)out, (size_t)len, s->ctx);
}
#endif

#ifdef NXSS_BINARY
/* CRC-32C (Castagnoli), bitwise: small and table-free. */
static uint32_t nxss__crc32c(const uint8_t *p, size_t n)
{
    uint32_t crc = 0xFFFFFFFFu;
    while (n--) {
        crc ^= *p++;
        for (int i = 0; i < 8; i++)
            crc = (crc >> 1) ^ (0x82F63B78u & (0u - (crc & 1u)));
    }
    return ~crc;
}

/* "NX" | type | seq | len LE | payload | crc32c LE (over type..payload) */
static void nxss__frame(struct nxss *s, uint8_t type, const uint8_t *payload,
                        size_t len)
{
    uint8_t f[6 + NXSS_MAX_PAYLOAD + 4];
    uint32_t crc;
    if (len > NXSS_MAX_PAYLOAD)
        return;
    f[0] = 'N';
    f[1] = 'X';
    f[2] = type;
    f[3] = s->seq++;
    f[4] = (uint8_t)(len & 0xFF);
    f[5] = (uint8_t)(len >> 8);
    if (len)
        memcpy(f + 6, payload, len);
    crc = nxss__crc32c(f + 2, 4 + len);
    for (int i = 0; i < 4; i++)
        f[6 + len + (size_t)i] = (uint8_t)(crc >> (8 * i));
    s->write(f, 6 + len + 4, s->ctx);
}

static size_t nxss__put_str(uint8_t *p, const char *t)
{
    size_t n = strlen(t);
    if (n > 32)
        n = 32;
    p[0] = (uint8_t)n;
    memcpy(p + 1, t, n);
    return n + 1;
}
#endif /* NXSS_BINARY */

static inline void nxss_init(struct nxss *s, nxss_write_fn write, void *ctx,
                             const char *vendor, const char *model,
                             const char *serial,
                             const struct nxss_channel *channels,
                             size_t channel_count)
{
    memset(s, 0, sizeof *s);
    s->write = write;
    s->ctx = ctx;
    s->vendor = vendor;
    s->model = model;
    s->serial = serial;
    s->channels = channels;
    s->channel_count = channel_count;
}

static inline int nxss_streaming(const struct nxss *s)
{
    return s->streaming;
}

/* Report a channel's state (255 = the whole device).  Call it for every
 * channel right after streaming starts and whenever the state changes. */
static inline void nxss_status(struct nxss *s, uint8_t channel,
                               enum nxss_status_code code)
{
    if (!s->streaming)
        return;
#ifdef NXSS_BINARY
    {
        uint8_t p[2] = {channel, (uint8_t)code};
        nxss__frame(s, 6, p, 2);
    }
#else
    {
        char b[24];
        snprintf(b, sizeof b, "NXS,%u,%u", (unsigned)channel, (unsigned)code);
        nxss__line(s, b);
    }
#endif
}

/* Send measured values of one channel: one value for a numeric, one per
 * part for a group, a batch of consecutive samples (at most 100 ms) for a
 * wave.  Values are raw integers; the host applies scale_exp. */
static inline void nxss_values(struct nxss *s, uint8_t channel,
                               const int32_t *values, size_t count)
{
    if (!s->streaming || count == 0)
        return;
#ifdef NXSS_BINARY
    {
        /* channel | t_ms LE | count LE | count x int32 LE */
        uint8_t p[NXSS_MAX_PAYLOAD];
        size_t at = 7;
        if (count > 256 || 7 + count * 4 > sizeof p)
            return; /* too long for one frame: send fewer samples per call */
        p[0] = channel;
        for (int i = 0; i < 4; i++)
            p[1 + i] = (uint8_t)(s->now_ms >> (8 * i));
        p[5] = (uint8_t)(count & 0xFF);
        p[6] = (uint8_t)(count >> 8);
        for (size_t i = 0; i < count; i++)
            for (int k = 0; k < 4; k++)
                p[at++] = (uint8_t)((uint32_t)values[i] >> (8 * k));
        nxss__frame(s, 5, p, at);
    }
#else
    {
        char b[NXSS_MAX_LINE + 1];
        int n = snprintf(b, sizeof b, "NXD,%u", (unsigned)channel);
        for (size_t i = 0; i < count; i++) {
            int m = snprintf(b + n, sizeof b - (size_t)n, ",%ld", (long)values[i]);
            if (m < 0 || (size_t)(n + m) >= sizeof b)
                return; /* too long for one line: send fewer samples per call */
            n += m;
        }
        nxss__line(s, b);
    }
#endif
}

static inline void nxss_value(struct nxss *s, uint8_t channel, int32_t value)
{
    nxss_values(s, channel, &value, 1);
}

static void nxss__describe(struct nxss *s)
{
#ifdef NXSS_BINARY
    uint8_t p[NXSS_MAX_PAYLOAD];
    size_t at = 0, need = 2 + 4 + strlen(s->vendor) + strlen(s->model) +
                         strlen(s->serial) + 1;
    for (size_t i = 0; i < s->channel_count; i++)
        need += 8 + strlen(s->channels[i].id) + strlen(s->channels[i].unit);
    if (need > sizeof p)
        return; /* description does not fit: raise NXSS_MAX_PAYLOAD */
    p[at++] = NXSS_VERSION;
    at += nxss__put_str(p + at, s->vendor);
    at += nxss__put_str(p + at, s->model);
    at += nxss__put_str(p + at, s->serial);
    at += nxss__put_str(p + at, "1"); /* firmware label */
    p[at++] = (uint8_t)s->channel_count;
    for (size_t i = 0; i < s->channel_count; i++) {
        const struct nxss_channel *c = &s->channels[i];
        p[at++] = c->channel;
        at += nxss__put_str(p + at, c->id);
        p[at++] = c->kind;
        at += nxss__put_str(p + at, c->unit);
        p[at++] = (uint8_t)c->scale_exp;
        p[at++] = (uint8_t)(c->rate_hz & 0xFF);
        p[at++] = (uint8_t)(c->rate_hz >> 8);
        p[at++] = 1; /* samples are int32 */
    }
    nxss__frame(s, 2, p, at);
#else
    char b[160];
    snprintf(b, sizeof b, "NXI,%d,%s,%s,%s", NXSS_VERSION, s->vendor, s->model,
             s->serial);
    nxss__line(s, b);
    for (size_t i = 0; i < s->channel_count; i++) {
        const struct nxss_channel *c = &s->channels[i];
        if (c->rate_hz)
            snprintf(b, sizeof b, "NXC,%u,%s,%s,%d,%u", (unsigned)c->channel,
                     c->id, c->unit, (int)c->scale_exp, (unsigned)c->rate_hz);
        else
            snprintf(b, sizeof b, "NXC,%u,%s,%s,%d", (unsigned)c->channel,
                     c->id, c->unit, (int)c->scale_exp);
        nxss__line(s, b);
    }
    nxss__line(s, "NXE");
#endif
}

/* One host message: 1 hello(version), 3 start, 4 stop. */
static void nxss__host_msg(struct nxss *s, int type, int version)
{
    if (type == 1) {
        if (version != NXSS_VERSION)
            return; /* another version: stay silent */
        s->streaming = 0;
        nxss__describe(s);
    } else if (type == 3) {
        s->streaming = 1;
    } else if (type == 4) {
        s->streaming = 0;
    }
}

#ifndef NXSS_BINARY
static void nxss__sentence(struct nxss *s)
{
    /* rx holds "<body>*hh" */
    char *star = memchr(s->rx, '*', s->rx_len);
    uint8_t x = 0;
    unsigned want;
    if (!star || (size_t)(s->rx + s->rx_len - star) != 3)
        return;
    for (char *p = s->rx; p < star; p++)
        x ^= (uint8_t)*p;
    s->rx[s->rx_len] = 0;
    if (sscanf(star + 1, "%2x", &want) != 1 || want != x)
        return;
    *star = 0;
    if (strcmp(s->rx, "NXH,1") == 0)
        nxss__host_msg(s, 1, 1);
    else if (strcmp(s->rx, "NXG") == 0)
        nxss__host_msg(s, 3, 0);
    else if (strcmp(s->rx, "NXP") == 0)
        nxss__host_msg(s, 4, 0);
    /* anything else, including another version's hello: stay silent */
}
#endif

/* Feed every byte received from the host.  Returns 1 when streaming just
 * started: report the status of every channel now. */
static inline int nxss_rx_byte(struct nxss *s, uint8_t byte)
{
    int was = s->streaming;
#ifdef NXSS_BINARY
    /* Collect "NX" type seq lenL lenH payload crc; host payloads are 0 or 1
     * byte, so anything longer is not for us.  On any mismatch, start over
     * at this byte: the host's text hello shares the wire. */
    uint8_t *f = (uint8_t *)s->rx;
    if (s->rx_len >= sizeof s->rx)
        s->rx_len = 0;
    f[s->rx_len++] = byte;
    if ((s->rx_len == 1 && f[0] != 'N') || (s->rx_len == 2 && f[1] != 'X')) {
        s->rx_len = (byte == 'N') ? 1 : 0;
        f[0] = 'N';
    } else if (s->rx_len >= 6) {
        size_t len = (size_t)f[4] | ((size_t)f[5] << 8);
        if (len > 1) {
            s->rx_len = 0;
        } else if (s->rx_len == 6 + len + 4) {
            uint32_t crc = 0;
            for (int i = 0; i < 4; i++)
                crc |= (uint32_t)f[6 + len + (size_t)i] << (8 * i);
            if (crc == nxss__crc32c(f + 2, 4 + len))
                nxss__host_msg(s, f[2], len ? f[6] : 0);
            s->rx_len = 0;
        }
    }
#else
    if (byte == '$') { /* a sentence starts here, whatever came before */
        s->rx_open = 1;
        s->rx_len = 0;
    } else if (byte == '\r' || byte == '\n') {
        if (s->rx_open)
            nxss__sentence(s);
        s->rx_open = 0;
    } else if (s->rx_open) {
        if (s->rx_len + 1 < sizeof s->rx)
            s->rx[s->rx_len++] = (char)byte;
        else
            s->rx_open = 0; /* longer than any host sentence: not ours */
    }
#endif
    return !was && s->streaming;
}

#endif /* NXSS_SENSOR_H */
