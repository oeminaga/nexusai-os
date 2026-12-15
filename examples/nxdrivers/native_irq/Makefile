ROOT := $(abspath ../../..)
CLANG ?= clang
LD.LLD ?= rust-lld
PYTHON ?= $(if $(wildcard $(ROOT)/.venv/bin/python3),$(ROOT)/.venv/bin/python3,python3)
NAME ?= native-irq
SCRIPT_ID ?= 45
BUS ?= gic
ADDRESS ?= 27
VERSION ?= 1
BUILD_DIR ?= $(ROOT)/target/nativeirq
CPPFLAGS ?=
CFLAGS := --target=aarch64-none-elf -ffreestanding -fno-builtin -fno-stack-protector -fdata-sections -ffunction-sections -Os -Wall -Wextra

.PHONY: all package sign clean
all: package
package: $(BUILD_DIR)/$(NAME).nxdrv
sign: $(BUILD_DIR)/$(NAME).nsmf

$(BUILD_DIR)/driver.o: driver.c $(ROOT)/include/nexusai_el1_module.h
	@mkdir -p $(BUILD_DIR)
	$(CLANG) $(CPPFLAGS) $(CFLAGS) -c $< -o $@

$(BUILD_DIR)/native.elf: $(BUILD_DIR)/driver.o Makefile link.ld
	$(LD.LLD) -flavor gnu -T link.ld -o $@ $(BUILD_DIR)/driver.o

$(BUILD_DIR)/$(NAME).nxdrv: $(BUILD_DIR)/native.elf
	$(PYTHON) $(ROOT)/tools/nxdrv.py pack --elf $< --name $(NAME) --script-id $(SCRIPT_ID) --bus $(BUS) --address $(ADDRESS) --native-el1 --resident --irq --out $@

$(BUILD_DIR)/$(NAME).nsmf: $(BUILD_DIR)/$(NAME).nxdrv
	@test -n "$(KEY)" || { echo "set KEY=<operator-ed25519.pem>"; exit 1; }
	$(PYTHON) $(ROOT)/tools/nxdrv.py sign --priv $(KEY) --package $< --script-id $(SCRIPT_ID) --version $(VERSION) --out $@

clean:
	rm -rf $(BUILD_DIR)
