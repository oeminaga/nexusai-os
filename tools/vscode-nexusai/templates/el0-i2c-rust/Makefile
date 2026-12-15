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

$(BUILD_DIR)/start.o: start.S
	@mkdir -p $(BUILD_DIR)
	clang --target=aarch64-none-elf -c $< -o $@

$(BUILD_DIR)/probe.elf: driver.rs $(BUILD_DIR)/start.o Makefile link.ld
	$(RUSTC) --target aarch64-unknown-none --edition=2021 $(RUSTFLAGS) -C link-arg=$(BUILD_DIR)/start.o driver.rs -o $@

$(BUILD_DIR)/$(NAME).nxdrv: $(BUILD_DIR)/probe.elf
	$(PYTHON) $(ROOT)/tools/nxdrv.py pack --elf $< --name $(NAME) --script-id $(SCRIPT_ID) --bus $(BUS) --address $(ADDRESS) --out $@

$(BUILD_DIR)/$(NAME).nsmf: $(BUILD_DIR)/$(NAME).nxdrv
	@test -n "$(KEY)" || { echo "set KEY=<operator-ed25519.pem>"; exit 1; }
	$(PYTHON) $(ROOT)/tools/nxdrv.py sign --priv $(KEY) --package $< --script-id $(SCRIPT_ID) --version $(VERSION) --out $@

clean:
	rm -rf $(BUILD_DIR)
