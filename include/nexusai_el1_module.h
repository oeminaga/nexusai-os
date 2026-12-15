/* NexusAI OS native EL1 module ABI, GPL-2.0-only. */
#ifndef NEXUSAI_EL1_MODULE_H
#define NEXUSAI_EL1_MODULE_H

#include <stdint.h>

#define NX_EL1_MODULE_ABI_VERSION 1u
#define NX_EL1_MODULE_ALIAS_BASE UINT64_C(0x200000000)
#define NX_EL1_MODULE_LOAD_BYTES UINT64_C(0x200000)

/* Native modules are fully privileged kernel code, not sandboxed apps. */
typedef struct {
    uint32_t abi_version;
    uint32_t reserved;
    void (*log)(const uint8_t *text, uint64_t len);
    int32_t (*irq_enable)(uint32_t irq_id, uint8_t priority);
    int32_t (*irq_disable)(uint32_t irq_id);
    uint32_t (*mmio_read32)(uint64_t address);
    void (*mmio_write32)(uint64_t address, uint32_t value);
    uint64_t (*monotonic_ticks)(void);
} nx_el1_kernel_api;

int32_t nx_module_init(const nx_el1_kernel_api *api);
void nx_module_poll(void);
void nx_module_irq(uint32_t irq_id);
void nx_module_deinit(void);

#endif
