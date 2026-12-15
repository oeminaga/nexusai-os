#include "nexusai_rtos.h"

#ifdef OUT_OF_SCOPE
static const char probe_bus[] = "i2c1";
static const char success[] = "nxdrv: ERROR out-of-scope transfer was allowed\n";
#else
static const char probe_bus[] = "virtual0";
static const char success[] = "nxdrv: virtual probe PASS\n";
#endif

static const char failure[] = "nxdrv: probe refused as expected\n";
static const char io_error[] = "nxdrv: probe I/O error\n";
static const char fs_path[] = "/etc/agentic";
static const char fs_success[] = "nxdrv: fs scope PASS\n";
static const char fs_error[] = "nxdrv: ERROR fs scope bypass\n";

static unsigned length(const char *text) {
    unsigned n = 0;
    while (text[n] != 0) {
        n++;
    }
    return n;
}

int main(int argc, char **argv) {
    (void)argc;
    (void)argv;
    (void)success;
    (void)failure;
    (void)io_error;
    unsigned char fs_buffer = 0;
    int64_t fs_result = nx_svc6(12, (uint64_t)fs_path, length(fs_path),
                                (uint64_t)&fs_buffer, 1, 0, 0);
    if (fs_result != NX_EPERM) {
        nx_write(1, fs_error, length(fs_error));
        return 2;
    }
    nx_write(1, fs_success, length(fs_success));
    unsigned char write_byte = 0;
    unsigned char read_byte = 0xff;
    nx_i2c_request request = {
        .bus_ptr = (uint64_t)probe_bus,
        .bus_len = length(probe_bus),
        .address = 0x48,
        .reserved = 0,
        .write_ptr = (uint64_t)&write_byte,
        .write_len = 1,
        .read_ptr = (uint64_t)&read_byte,
        .read_len = 1,
    };
    int64_t result = nx_i2c_xfer(&request);
#ifdef OUT_OF_SCOPE
    if (result < 0) {
        nx_write(1, failure, length(failure));
        return 0;
    }
    nx_write(1, success, length(success));
    return 2;
#else
    if (result == 1 && read_byte == 0) {
        nx_write(1, success, length(success));
        return 0;
    }
    nx_write(1, io_error, length(io_error));
    return 2;
#endif
}
