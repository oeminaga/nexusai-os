#include "../../../include/nexusai_el1_module.h"

static const nx_el1_kernel_api *kernel;
static unsigned init_seen;
static unsigned poll_seen;
static unsigned irq_seen;

static unsigned length(const char *text) {
    unsigned n = 0;
    while (text[n] != 0) {
        n++;
    }
    return n;
}

static void log(const char *text) {
    kernel->log((const uint8_t *)text, length(text));
}

int32_t nx_module_init(const nx_el1_kernel_api *api) {
    kernel = api;
    init_seen = 1;
    log("native: init PASS\n");
    return 0;
}

void nx_module_poll(void) {
    if (init_seen && !poll_seen) {
        poll_seen = 1;
        log("native: resident poll PASS\n");
    }
}

void nx_module_irq(uint32_t irq_id) {
    if (irq_id == 27 && !irq_seen) {
        irq_seen = 1;
        log("native: irq PASS\n");
    }
}

void nx_module_deinit(void) {
    log("native: deinit PASS\n");
    poll_seen = 0;
    irq_seen = 0;
}
