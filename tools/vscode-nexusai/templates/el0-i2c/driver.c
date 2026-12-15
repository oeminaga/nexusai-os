#include "nexusai_rtos.h"

#define WHO_AM_I_REGISTER 0x00
#define EXPECTED_ID 0x00

static const char driver_bus[] = "{{BUS}}";
static const char success[] = "nxdrv: {{NAME}} device ID matched\n";
static const char mismatch[] = "nxdrv: {{NAME}} unexpected device ID or I/O error\n";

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
    unsigned char reg = WHO_AM_I_REGISTER;
    unsigned char id = 0xff;
    nx_i2c_request request = {
        .bus_ptr = (uint64_t)driver_bus,
        .bus_len = length(driver_bus),
        .address = {{ADDRESS}},
        .reserved = 0,
        .write_ptr = (uint64_t)&reg,
        .write_len = 1,
        .read_ptr = (uint64_t)&id,
        .read_len = 1,
    };
    int64_t result = nx_i2c_xfer(&request);
    if (result == 1 && id == EXPECTED_ID) {
        nx_write(1, success, length(success));
        return 0;
    }
    nx_write(1, mismatch, length(mismatch));
    return 2;
}
