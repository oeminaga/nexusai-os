ROOT := $(abspath ../../..)
RUSTC ?= rustc
LD.LLD ?= rust-lld
PYTHON ?= $(if $(wildcard $(ROOT)/.venv/bin/python3),$(ROOT)/.venv/bin/python3,python3)
NAME ?= {{NAME}}
SCRIPT_ID ?= {{SCRIPT_ID}}
BUS ?= {{BUS}}
ADDRESS ?= {{ADDRESS}}
VERSION ?= {{VERSION}}
BUILD_DIR ?= $(ROOT)/target/nxdrivers/{{DIRECTORY}}
RUSTFLAGS := -C opt-level=2 -C panic=abort -C relocation-model=static -C code-model=small -C linker=$(LD.LLD) -C link-arg=-Tlink.ld

.PHONY: all package sign clean
all: package
package: $(BUILD_DIR)/$(NAME).nxdrv
sign: $(BUILD_DIR)/$(NAME).nsmf

$(BUILD_DIR)/native.elf: driver.rs Makefile link.ld
	@mkdir -p $(BUILD_DIR)
	$(RUSTC) --target aarch64-unknown-none --edition=2021 $(RUSTFLAGS) driver.rs -o $@

$(BUILD_DIR)/$(NAME).nxdrv: $(BUILD_DIR)/native.elf
	$(PYTHON) $(ROOT)/tools/nxdrv.py pack --elf $< --name $(NAME) --script-id $(SCRIPT_ID) --bus $(BUS) --address $(ADDRESS) {{NATIVE_FLAGS}} --out $@

$(BUILD_DIR)/$(NAME).nsmf: $(BUILD_DIR)/$(NAME).nxdrv
	@test -n "$(KEY)" || { echo "set KEY=<operator-ed25519.pem>"; exit 1; }
	$(PYTHON) $(ROOT)/tools/nxdrv.py sign --priv $(KEY) --package $< --script-id $(SCRIPT_ID) --version $(VERSION) --out $@

clean:
	rm -rf $(BUILD_DIR)
