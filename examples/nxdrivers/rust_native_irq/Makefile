ROOT := $(abspath ../../..)
RUSTC ?= rustc
LD.LLD ?= rust-lld
PYTHON ?= $(if $(wildcard $(ROOT)/.venv/bin/python3),$(ROOT)/.venv/bin/python3,python3)
NAME ?= rust-native-irq
SCRIPT_ID ?= 47
BUS ?= gic
ADDRESS ?= 27
VERSION ?= 1
BUILD_DIR ?= $(ROOT)/target/nxdrivers/rust_native_irq
RUSTFLAGS := -C opt-level=2 -C panic=abort -C relocation-model=static -C code-model=small -C linker=$(LD.LLD) -C link-arg=-Tlink.ld

.PHONY: all package sign clean
all: package
package: $(BUILD_DIR)/$(NAME).nxdrv
sign: $(BUILD_DIR)/$(NAME).nsmf

$(BUILD_DIR)/native.elf: driver.rs Makefile link.ld
	@mkdir -p $(BUILD_DIR)
	$(RUSTC) --target aarch64-unknown-none --edition=2021 $(RUSTFLAGS) $(CPPFLAGS) driver.rs -o $@

$(BUILD_DIR)/$(NAME).nxdrv: $(BUILD_DIR)/native.elf
	$(PYTHON) $(ROOT)/tools/nxdrv.py pack --elf $< --name $(NAME) --script-id $(SCRIPT_ID) --bus $(BUS) --address $(ADDRESS) --native-el1 --resident --irq --out $@

$(BUILD_DIR)/$(NAME).nsmf: $(BUILD_DIR)/$(NAME).nxdrv
	@test -n "$(KEY)" || { echo "set KEY=<operator-ed25519.pem>"; exit 1; }
	$(PYTHON) $(ROOT)/tools/nxdrv.py sign --priv $(KEY) --package $< --script-id $(SCRIPT_ID) --version $(VERSION) --out $@

clean:
	rm -rf $(BUILD_DIR)
