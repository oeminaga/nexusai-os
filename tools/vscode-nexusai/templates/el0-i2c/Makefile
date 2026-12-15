ROOT := $(abspath ../../..)
CLANG ?= clang
LD.LLD ?= rust-lld
PYTHON ?= $(if $(wildcard $(ROOT)/.venv/bin/python3),$(ROOT)/.venv/bin/python3,python3)
NAME ?= {{NAME}}
SCRIPT_ID ?= {{SCRIPT_ID}}
BUS ?= {{BUS}}
ADDRESS ?= {{ADDRESS}}
VERSION ?= {{VERSION}}
BUILD_DIR ?= $(ROOT)/target/nxdrivers/{{DIRECTORY}}
CPPFLAGS ?=
CFLAGS := --target=aarch64-none-elf -ffreestanding -fno-builtin -fno-stack-protector -fdata-sections -ffunction-sections -Os -Wall -Wextra -I$(ROOT)/include

.PHONY: all package sign clean
all: package
package: $(BUILD_DIR)/$(NAME).nxdrv
sign: $(BUILD_DIR)/$(NAME).nsmf

$(BUILD_DIR)/start.o: start.S
	@mkdir -p $(BUILD_DIR)
	$(CLANG) $(CPPFLAGS) $(CFLAGS) -c $< -o $@

$(BUILD_DIR)/driver.o: driver.c $(ROOT)/include/nexusai_rtos.h
	@mkdir -p $(BUILD_DIR)
	$(CLANG) $(CPPFLAGS) $(CFLAGS) -c $< -o $@

$(BUILD_DIR)/probe.elf: $(BUILD_DIR)/start.o $(BUILD_DIR)/driver.o Makefile link.ld
	$(LD.LLD) -flavor gnu -T link.ld -o $@ $(BUILD_DIR)/start.o $(BUILD_DIR)/driver.o

$(BUILD_DIR)/$(NAME).nxdrv: $(BUILD_DIR)/probe.elf
	$(PYTHON) $(ROOT)/tools/nxdrv.py pack --elf $< --name $(NAME) --script-id $(SCRIPT_ID) --bus $(BUS) --address $(ADDRESS) --out $@

$(BUILD_DIR)/$(NAME).nsmf: $(BUILD_DIR)/$(NAME).nxdrv
	@test -n "$(KEY)" || { echo "set KEY=<operator-ed25519.pem>"; exit 1; }
	$(PYTHON) $(ROOT)/tools/nxdrv.py sign --priv $(KEY) --package $< --script-id $(SCRIPT_ID) --version $(VERSION) --out $@

clean:
	rm -rf $(BUILD_DIR)
