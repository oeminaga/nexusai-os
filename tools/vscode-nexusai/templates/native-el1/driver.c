#include "nexusai_el1_module.h"

#define DRIVER_IRQ {{ADDRESS}}

static const nx_el1_kernel_api *kernel;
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
    if (kernel) {
        kernel->log((const uint8_t *)text, length(text));
    }
}

int32_t nx_module_init(const nx_el1_kernel_api *api) {
    if (!api || api->abi_version != NX_EL1_MODULE_ABI_VERSION) {
        return -1;
    }
    kernel = api;
{{IRQ_INIT}}
    log("native: {{NAME}} initialized\n");
    return 0;
}

void nx_module_poll(void) {
    if (!poll_seen) {
        poll_seen = 1;
        log("native: {{NAME}} poll\n");
    }
}

void nx_module_irq(uint32_t irq_id) {
{{IRQ_BODY}}
}

void nx_module_deinit(void) {
{{IRQ_DEINIT}}
    log("native: {{NAME}} deinitialized\n");
    poll_seen = 0;
    irq_seen = 0;
    kernel = 0;
}
