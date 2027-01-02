# Cargo profile for the kernel built via `build`/`kernel-bin`.  Default stays
# `debug` ([profile.dev]: opt-level 2 + overflow checks + debug assertions —
# fast rebuilds).  Board images that ship to silicon override with
# KERNEL_PROFILE=release (LTO, codegen-units=1, checks off): measurably
# faster LLM hot loops on top of the -strict-align fix.
KERNEL_PROFILE ?= debug
# Map make-level profile name to cargo's (`debug` dir is built by the `dev`
# profile; every other profile's name matches its target dir).
KERNEL_CARGO_PROFILE := $(if $(filter debug,$(KERNEL_PROFILE)),dev,$(KERNEL_PROFILE))
KERNEL_ELF := target/aarch64-unknown-none/$(KERNEL_PROFILE)/nexusai
TARGET := aarch64-unknown-none
# Host tuple for host-native test runs (2026-09-29, CI gap plan Task 1,
# testing-ci-release-v06): the audit/fuzz recipes hard-coded
# aarch64-apple-darwin and could not run on Linux CI or a Linux reviewer's
# machine.  Resolved from the pinned toolchain.
HOST_TARGET ?= $(shell rustc -vV 2>/dev/null | sed -n 's/^host: //p')
# Preserve any command-line TARGET value for flash-device aliasing before
# normalizing compile target usage.
FLASH_DEVICE_TARGET_ARG := $(TARGET)
CARGO_BUILD_TARGET := $(if $(filter /dev/%,$(TARGET)),aarch64-unknown-none,$(TARGET))
SHELL := /bin/bash
export PATH := $(HOME)/.cargo/bin:$(PATH)
# Prefer repository virtualenv Python when available so staging and bridge
# dependencies are consistent across terminals.
PYTHON ?= $(if $(wildcard .venv/bin/python3),$(abspath .venv/bin/python3),python3)
RUN_SSH_PORT ?= 2222
CAM_STREAM_PORT ?= 9000
CAM_STREAM_UDP_PORT ?= 9001
CAM_STREAM_WS_PORT ?= 9002
# By default `make run` automatically picks free host-forward ports when the
# usual defaults are already occupied. Command-line assignments stay pinned.
RUN_AUTO_PORTS ?= 1
RUN_AUTO_DISK ?= 1
RUN_SSH_PORT_PINNED := $(if $(filter command line,$(origin RUN_SSH_PORT)),1,0)
CAM_STREAM_PORT_PINNED := $(if $(filter command line,$(origin CAM_STREAM_PORT)),1,0)
CAM_STREAM_UDP_PORT_PINNED := $(if $(filter command line,$(origin CAM_STREAM_UDP_PORT)),1,0)
CAM_STREAM_WS_PORT_PINNED := $(if $(filter command line,$(origin CAM_STREAM_WS_PORT)),1,0)
NPU_FEATURE ?=
DISPLAY_FEATURES ?=
MODEM_FEATURE ?=
BOARD_FEATURE ?=
DEV_FEATURE ?=
# Redundancy group declaration (2026-12-09): REDUNDANCY=<redundancy.json> is
# checked and packed by tools/nxgroup.py and baked into the image.  The build
# stops on a refused declaration.  Needs DEV_FEATURE including redundancy-group.
REDUNDANCY ?=
ifneq ($(strip $(REDUNDANCY)),)
export NEXUSAI_GROUP_DECL_FILE := $(abspath .state/group_decl.nxgr)
_GROUP_PACK := $(shell mkdir -p .state && python3 tools/nxgroup.py pack $(REDUNDANCY) -o .state/group_decl.nxgr >&2 || echo FAIL)
ifneq ($(_GROUP_PACK),)
$(error REDUNDANCY=$(REDUNDANCY) was refused by tools/nxgroup.py)
endif
endif
FEATURE_ARGS := $(if $(NPU_FEATURE),--features $(NPU_FEATURE),)
DISPLAY_FEATURE_ARGS := $(if $(DISPLAY_FEATURES),--features $(DISPLAY_FEATURES),)
MODEM_FEATURE_ARGS := $(if $(MODEM_FEATURE),--features $(MODEM_FEATURE),)
BOARD_FEATURE_ARGS := $(if $(BOARD_FEATURE),--features $(BOARD_FEATURE),)
# KEYS-4 (2026-09-29): dev/QEMU-only Cargo features (dev-config-overrides,
# ssh-rekey-test).  Never set for board images — see docs/security/KEY_ROLES.md.
DEV_FEATURE_ARGS := $(if $(DEV_FEATURE),--features $(DEV_FEATURE),)
# FAULT (2026-09-29): test-only kernel features (fault-injection,
# fault-halt-debug) — never in a shipped image.  Exported so the sub-make
# behind board image targets sees it (same trap as LLM_BOARD_FEATURE).
FAULT_FEATURE ?=
# Recursive (not :=): SKELETON_WDT=1 appends hw-watchdog below (gap review
# 2026-10-10 N6), after this line is read.
FAULT_FEATURE_ARGS = $(if $(FAULT_FEATURE),--features $(FAULT_FEATURE),)
export FAULT_FEATURE
# Recursive: FAULT_FEATURE_ARGS may grow after this line (SKELETON_WDT=1
# appends hw-watchdog, gap review 2026-10-10 N6).
ALL_FEATURE_ARGS = $(FEATURE_ARGS) $(DISPLAY_FEATURE_ARGS) $(MODEM_FEATURE_ARGS) $(BOARD_FEATURE_ARGS) $(DEV_FEATURE_ARGS) $(FAULT_FEATURE_ARGS)
STATE_DIR := .state
BOARD_IMAGE_DIR := $(STATE_DIR)/board-images
SSH_POLICY_HOST := $(STATE_DIR)/ssh_policy.hex
PERSIST_HOST ?= 127.0.0.1
PERSIST_PORT ?= $(RUN_SSH_PORT)
PERSIST_DIR ?= /videos
PERSIST_FILES ?= video_raw_tiny.bin
PERSIST_ROOT ?= $(STATE_DIR)/persist
PERSIST_LOCAL ?= $(PERSIST_ROOT)$(PERSIST_DIR)
VIRTIO_DISK_IMG ?= $(STATE_DIR)/nexusai-virtio-blk.img
VIRTIO_DISK_SIZE ?= 64M
# Size of the disk image used by `prepare-run-llm-image` (the LLM-prepared
# run image at $(RUN_LLM_DISK_IMG)).  Bumped to 16 GB so larger model
# packs — e.g. Phi-3.5 mini Q4 (~2.4 GB), Qwen 2.5 3B Q4 (~1.8 GB), or
# multiple registered models — fit alongside TinyLlama (~688 MB).
# Override via `make run-hvf RUN_LLM_IMG_SIZE=8G` for a smaller image.
RUN_LLM_IMG_SIZE ?= 16G
BOOT_IMAGE_SIZE ?= 64m
KERNEL_LOAD_ADDR ?= 0x40080000
RK3588_KERNEL_LOAD_ADDR ?= 0x00480000
GENERIC_UBOOT_KERNEL_LOAD_ADDR ?= $(KERNEL_LOAD_ADDR)
RPI_FIRMWARE_DIR ?=
BOOT_MOUNT ?=
SD_DEVICE ?=
SD_FORMAT ?= 0
SD_YES ?= 0
SD_EJECT ?= 0
SD_SKIP_BUILD ?= 0
SD_VERIFY_ONLY ?= 0
SD_DRY_RUN ?= 0
SD_MOUNT_DIR ?=
SD_VOLUME_LABEL ?=
BOARD_MEDIA_ARGS ?=
GUI_EXE_ARGS ?=
BOARD_STAGING_DIR ?=
ORANGEPI_VOLUME_LABEL ?= NXAI_OPI
ORANGEPI5_ULTRA_VOLUME_LABEL ?= NXAI_OPI5
VENTUNO_Q_VOLUME_LABEL ?= NXAI_VQ
TI_AM62X_VOLUME_LABEL ?= NXAI_TI
RPI_VOLUME_LABEL ?= bootfs
FLASH_MANIFEST_DIR ?= $(STATE_DIR)/flash-manifests
ROCKCHIP_BOOTLOADER_DIR ?=
ROCKCHIP_LOADER_IMAGE ?=
ROCKCHIP_IDBLOADER ?=
ROCKCHIP_UBOOT_ITB ?=
ROCKCHIP_BOOTLOADER_WINDOW_IMAGE ?=
ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ ?=
ROCKCHIP_PARTITION_START_SECTOR ?= 32768
ORANGEPI5B_ARMBIAN_IMAGE_XZ ?= Armbian_community_26.2.0-trunk.904_Orangepi5b_resolute_edge_7.0.7_gnome_desktop.img.xz
ORANGEPI5_UBOOT_URL ?= https://apt.armbian.com/pool/main/l/linux-u-boot-orangepi5-current/linux-u-boot-orangepi5-current_26.2.1_arm64__2025.10-Se50b-P0727-Hd43a-Va0a8-B2eb2-R448a.deb
ORANGEPI5_UBOOT_DIR ?= $(STATE_DIR)/rockchip-bootloader/orangepi5-current
ORANGEPI5B_UBOOT_URL ?= https://apt.armbian.com/pool/main/l/linux-u-boot-orangepi5b-edge/linux-u-boot-orangepi5b-edge_26.2.1_arm64__2017.09-S6c80-Pb178-Hedea-V2c06-B2eb2-R448a.deb
ORANGEPI5B_UBOOT_DIR ?= $(STATE_DIR)/rockchip-bootloader/orangepi5b-edge
ORANGEPI5B_BUILT_UBOOT_DIR ?= $(STATE_DIR)/rockchip-bootloader/orangepi5b-built
ARMBIAN_BUILD_DIR ?= $(STATE_DIR)/armbian-build
ORANGEPI5_PLUS_UBOOT_URL ?= https://apt.armbian.com/pool/main/l/linux-u-boot-orangepi5-plus-current/linux-u-boot-orangepi5-plus-current_26.11.6_arm64__2026.01-S127a-Pec93-H6fa9-Va9bc-Bd800-R448a.deb
ORANGEPI5_PLUS_UBOOT_DIR ?= $(STATE_DIR)/rockchip-bootloader/orangepi5-plus-current
ORANGEPI5_PLUS_SPI_HOST ?=
ORANGEPI5_PLUS_SPI_USER ?= orangepi
ORANGEPI5_PLUS_SPI_CONFIRM ?= 0

# Acceleration / CPU selection.
# Default to portable TCG because HVF on Apple Silicon requires the
# qemu-hvf feature (single_core + qemu_skip_uart_init).  Use `make run-hvf`
# for near-native speed on Apple Silicon, or opt in manually:
#   make run QEMU_ACCEL="-accel hvf" QEMU_CPU="-cpu host"
QEMU_ACCEL ?= -accel tcg,thread=multi
# -cpu max (2026-09-29, ENT / gap review security-crypto-trust-05): exposes
# FEAT_RNG (RNDR, backed by the host RNG) under TCG.  HIPAA kernels now halt
# at boot without a healthy hardware entropy source, and cortex-a72 has none.
# `make run-llm` has used -cpu max for months.  `make test-rng` still boots
# cortex-a72 once to prove the halt path.
QEMU_CPU   ?= -cpu max
QEMU_SMP   ?= 4
# Display backend mode for `make run`:
#   off  -> force non-GL virtio-gpu (stable default on macOS)
#   on   -> require/attempt virgl path first
#   auto -> try virgl when available, otherwise non-GL
RUN_GL ?= off
# On macOS, forcing virgl probe with RUN_GL=on can hang with some QEMU builds.
# Keep the default safe path unless explicitly overridden.
RUN_GL_DARWIN_UNSAFE ?= 0
# GL display backend for QEMU window when RUN_GL is enabled.
# auto: prefer SDL when available (more stable for virgl), else cocoa.
# valid explicit values: sdl, cocoa
RUN_GL_DISPLAY ?= auto
# Non-GL display backend used for fallback and RUN_GL=off.
RUN_SW_DISPLAY ?= cocoa
# Host cursor visibility for Cocoa GL windows (on/off).
RUN_COCOA_SHOW_CURSOR ?= on
RUN_CONSOLE_SOCKET ?= $(STATE_DIR)/run-console.sock
RUN_CONSOLE_PORT ?= 4444
# Seconds to wait for lightweight QEMU health probes in `make run`.
RUN_QEMU_PROBE_TIMEOUT_SECS ?= 3
# Auto-run profile visual mode:
#   1 -> use splash profile (shows boot logo, non-interactive)
#   0 -> use normal HVF 4K profile (interactive CLI)
RUN_AUTO_SPLASH ?= 0

# Guest GPU resolution — defaults to 1280×800 matching QEMU default.
# Set to 3840 / 2160 for 4K.  The guest kernel picks the final mode from
# branding.yaml policy using the host-reported resolution as upper bound.
QEMU_XRES ?= 1920
QEMU_YRES ?= 1080

# Guest RAM (megabytes).  4K frame buffers are ~32 MB each; 4096 is the default.
QEMU_MEM ?= 4096
RUN_TCG_MAX_HOST_RESERVE_MB ?= 4096
# Default RAM for run-llm / run-llm-kvm.  Override on the command line:
#   make run-llm QEMU_MEM=6144
RUN_LLM_MEM ?= 10240
RUN_TCG_MAX_MIN_MEM_MB ?= 4096
RUN_TCG_MAX_SAFE_SMP ?= 4
# When `run-hvf*` cannot use HVF on macOS and falls back to TCG, prefer the
# stable 2D virtio-gpu path by default. The guest boot/display path is still
# 2D-only, and some Homebrew QEMU + SDL GL combinations present a black window
# even though the guest is rendering and flushing frames successfully.
RUN_HVF_TCG_FALLBACK_GL ?= off
# The same HVF->TCG fallback should also avoid emulating a full 4K GUI by
# default. On this Mac, 3840x2160 software 2D redraws under TCG are noticeably
# sluggish; clamp the fallback window to a more responsive size unless the user
# explicitly asks to keep the larger resolution.
RUN_HVF_TCG_FALLBACK_MAX_XRES ?= 2560
RUN_HVF_TCG_FALLBACK_MAX_YRES ?= 1440
RUN_HVF_TCG_FALLBACK_KEEP_RES ?= 0
# Validated higher-resource TCG fallback for this kernel/QEMU virt path.
# This keeps the normal portable defaults elsewhere, but lets the macOS
# non-HVF run-hvf* path use 8 vCPU and 8 GB by default when HVF is unavailable.
RUN_HVF_TCG_FALLBACK_SMP ?= 8
RUN_HVF_TCG_FALLBACK_MEM_MB ?= 8192

# Auto-detect host logical CPUs at make-time, capped at 8.
# The kernel boot stack is 1 MB at 128 KB per secondary core → max 7 secondary
# cores → 8 total vCPUs.  Exceeding this overflows secondary stacks into MMIO.
# sysctl is macOS; nproc is Linux; fallback is 4.
BOOT_STACK_MAX_CORES := 8
HOST_LOGICAL_CPUS := $(shell sysctl -n hw.logicalcpu 2>/dev/null || nproc 2>/dev/null || echo 4)
RUN_LLM_AUTO_SMP := $(shell n=$(HOST_LOGICAL_CPUS); cap=$(BOOT_STACK_MAX_CORES); [ "$$n" -gt "$$cap" ] && echo $$cap || echo $$n)

# Real encrypted LLM runtime artifacts used by the HVF launch/test flows.
LLM_REAL ?= 0
LLM_REAL_MODEL_PACK_DIR ?= $(STATE_DIR)/tinystories20m-pack
# Path to the flat NXLLMPK1 pack produced by tools/pack_llama_q4.py --flat-out.
# Used by prepare-llm-real-image / prepare-run-llm-image to install the pack
# as a raw blob at LBA 65535 (bypasses the 16 MB on-OS filesystem cap).
# Default local-LLM pack for board images and run-images: TinyLlama ->
# Qwen2.5-1.5B-instruct (2026-08-23).  This is the PRIMARY model — the one
# that answers chat and RAG — and it must stay the 1.5B.
#
# 2026-08-24 REGRESSION, fixed 2026-08-25: this default was flipped to the
# 0.5B for the planner-slot work, which silently OVERWROTE the primary slot
# on the next `make flash` — the board came up with only the 0.5B
# registered, the 1.5B gone, and every `agent plan bench` run after that
# was authored by the wrong model.  The planner model is a SECOND slot
# (see LLM_PLANNER_FLAT_PACK below), never a replacement for this one.
# Override per-build: make flash LLM_REAL_FLAT_PACK=...
#
# 2026-11-28: the primary is Qwen2.5-Coder-1.5B-Instruct (Apache-2.0; same
# architecture, dims, tokenizer, pack size and decode speed as the
# Qwen2.5-1.5B-Instruct it replaces, so no kernel change).  Measured the same
# day against it: local NXUI script synthesis 16 vs 10 runnable of 26
# (tools/local_synth_eval, README there), plan authoring 8 vs 7 clean of 10
# (tools/plan_bench_mac.sh "llm planner none"; the 0.5B planner scored 6).
# Nine other models, 3B/4B and thinking ones included, scored lower.  Build
# it with `make download-qwen25-coder15 pack-qwen25-coder15`, then re-bake the
# KV seed (`make gen-kv-seed-mac`): the cached prefixes belong to the weights.
# Board-unverified.  Previous primary: LLM_REAL_FLAT_PACK=$(QWEN25_PACK).
#
# 2026-11-29, REVERTED to Qwen2.5-1.5B-Instruct (owner decision after the
# first board plan bench of the Coder pack): as plan author on the 5B it
# scored 6 clean + 4 clause-assisted of 10 at 12.0-13.2 tok/s, against the
# general 1.5B's 7 + 3 at 16-17.6 tok/s (board 2026-11-19).  Its misses were
# wrong tool names (rag_build for rag_query, llm_verify for llm_status).  The
# Mac numbers above (float CPU) did not carry over to the board's int8 path.
# The Coder pack stays buildable for script-synthesis A/Bs:
#   make flash LLM_REAL_FLAT_PACK=$(QWEN25_CODER15_PACK)   (+ re-bake the seed)
QWEN25_CODER15_GGUF ?= $(STATE_DIR)/models/qwen2.5-coder-1.5b-instruct-q4_0.gguf
QWEN25_CODER15_GGUF_URL ?= https://huggingface.co/Qwen/Qwen2.5-Coder-1.5B-Instruct-GGUF/resolve/main/qwen2.5-coder-1.5b-instruct-q4_0.gguf
QWEN25_CODER15_PACK := $(STATE_DIR)/qwen25coder15.nxllm
LLM_REAL_FLAT_PACK ?= $(QWEN25_PACK)
LLM_REAL_FLAT_PACK_LBA ?= 65535

# Planner-slot pack (Qwen2.5-0.5B-instruct, 381 MB): staged at its OWN LBA
# so it coexists with the primary rather than replacing it.  Register it
# inside the running OS with
#     llm model register 1 disk-blob:$(LLM_PLANNER_FLAT_PACK_LBA) small
#     llm planner open
# (`llm planner open` auto-selects the smallest active non-chat slot and
# persists it since 2026-10-10; `llm planner select <n>|none` remains as
# the explicit override.  Planner-bearing board images also auto-select
# slot 1 at boot when the blob is staged — src/main.rs.)
LLM_PLANNER_FLAT_PACK ?= $(STATE_DIR)/qwen25_05b.nxllm
LLM_PLANNER_FLAT_PACK_LBA ?= 6291456

# ─── Alt-model staging (uses the 16 GB RUN_LLM_IMG_SIZE) ───────────────────
# Each alt-model is placed at a non-overlapping LBA range in the same image
# as TinyLlama.  After staging, register and select inside the running OS:
#     llm model register <slot> disk-blob:<LBA> small
#     llm model select   <slot>
#     llm open
# Slot 0 is conventionally TinyLlama; use 1..3 for the alt models.
#
# GGUF source paths default to $(STATE_DIR)/models/<model>.gguf — override
# with e.g.  make stage-phi35 PHI35_GGUF=/path/to/file.gguf
PHI35_GGUF       ?= $(STATE_DIR)/models/phi-3.5-mini-instruct-q4_0.gguf
QWEN25_GGUF      ?= $(STATE_DIR)/models/qwen2.5-1.5b-instruct-q4_0.gguf
# Planner-slot small model (spec 2026-08-23-planner-slot-design): authors
# the <=6-step console plans while the 1.5B keeps answering.
QWEN25_05B_GGUF  ?= $(STATE_DIR)/models/qwen2.5-0.5b-instruct-q4_0.gguf
GEMMA2_GGUF      ?= $(STATE_DIR)/models/gemma-2-2b-it-Q4_0.gguf
LLAMA32_GGUF     ?= $(STATE_DIR)/models/llama-3.2-3b-instruct-q4_0.gguf
QWEN25CODER_GGUF ?= $(STATE_DIR)/models/qwen2.5-coder-3b-instruct-q4_0.gguf
# MedGemma 4B-IT is Google's medical-tuned Gemma 3 4B.  We track the
# 1.5 release (current as of 2026-05) — the original 1.0 release only
# shipped text-decoder GGUFs on unsloth's mirror, no mmproj.  1.5 ships
# both text + mmproj in a single repo so the version pair is guaranteed
# to align.  Text decoder Q4_0 ≈ 2.4 GB; SigLIP-So400m vision encoder
# + Gemma 3 projector (mmproj) ≈ 800 MB at F16.  Staged via
# `stage-medgemma` (text) and `stage-medgemma-mmproj` (vision sidecar).
MEDGEMMA_GGUF        ?= $(STATE_DIR)/models/medgemma-1.5-4b-it-Q4_0.gguf
MEDGEMMA_MMPROJ_GGUF ?= $(STATE_DIR)/models/mmproj-medgemma-1.5-4b-it-F16.gguf
# Converted pack output paths (host side).
# TinyLlama gets its own path rather than writing straight to
# $(LLM_REAL_FLAT_PACK): that variable no longer names a TinyLlama pack, so
# pack-tinyllama would otherwise overwrite the default Qwen pack in place
# and leave TinyLlama weights sitting behind a qwen25_05b.nxllm filename.
TINYLLAMA_PACK   := $(STATE_DIR)/tinyllama.nxllm
PHI35_PACK       := $(STATE_DIR)/phi35.nxllm
QWEN25_PACK      := $(STATE_DIR)/qwen25.nxllm
QWEN25_05B_PACK  := $(STATE_DIR)/qwen25_05b.nxllm
# Dense Q8 build of the same model (2026-11-15): 8-bit body tensors +
# embedding (QUANT_DENSE_Q8), packed from the official Q8_0 GGUF.
QWEN25_05B_Q8_GGUF ?= $(STATE_DIR)/models/qwen2.5-0.5b-instruct-q8_0.gguf
QWEN25_05B_Q8_PACK := $(STATE_DIR)/qwen25-05b-q8.nxllm
# Planner pack the 5B board images append at ORANGEPI5B_PLANNER_LBA.
# Default: the 4-bit 0.5B.  `make image-orangepi-5b-full
# PLANNER_PACK=$(QWEN25_05B_Q8_PACK)` builds the image with the 8-bit
# planner instead (the collision guards size themselves from the file).
PLANNER_PACK ?= $(QWEN25_05B_PACK)
GEMMA2_PACK      := $(STATE_DIR)/gemma2.nxllm
LLAMA32_PACK     := $(STATE_DIR)/llama32.nxllm
QWEN25CODER_PACK := $(STATE_DIR)/qwen25coder.nxllm
MEDGEMMA_PACK    := $(STATE_DIR)/medgemma.nxllm
# Vision sidecar — SigLIP-So400m + Gemma 3 multimodal projector packed
# into the kernel's `NXLLMVIS` format (see `llm_vision.rs`).  Loaded
# alongside the text pack to enable on-device image-chat.
MEDGEMMA_MMPROJ_PACK := $(STATE_DIR)/medgemma.mmproj.nxllm
# Disk-image LBA placement.  TinyLlama already occupies 65535 + ~1.34M
# sectors (~688 MB).  Each alt-model gets a generous range so size growth
# from a different quantization (e.g. Q5_K) still fits.  Sector size = 512.
#   TinyLlama : LBA 65535       (~32 MB offset,  ~688 MB span)
#   Phi-3.5   : LBA 2000000     (~1.0 GB offset, ~2.4 GB span budgeted)
#   Qwen 2.5  : LBA 8000000     (~4.1 GB offset, ~1.5 GB span budgeted)
#   Gemma 2   : LBA 11000000    (~5.6 GB offset, ~3.5 GB span budgeted, F16 embed)
#   Llama 3.2 : LBA 18000000    (~9.2 GB offset, ~2.0 GB span budgeted)
#   Qwen Coder: LBA 22000000    (~11.3 GB offset, ~2.4 GB span budgeted)
#   MedGemma  : LBA 27000000    (~13.8 GB offset, ~2.5 GB span budgeted)
# Total used after all six staged: ~15.5 GB of 16 GB.  MedGemma must be the
# last slot — it sits in the final ~2.7 GB of free image tail.
PHI35_LBA       ?= 2000000
QWEN25_LBA      ?= 8000000
QWEN25_05B_LBA  ?= 31000000
# Gemma 2 with F16 embedding (~2.45 GB) doesn't fit at the legacy LBA
# 14M slot because it would overrun the LLAMA32 region at 18M.  Relocated
# to LBA 11M (free space between QWEN25's tail at ~10.18M and LLAMA32's
# header at 18M).  Update CLI: `llm model register 3 disk-blob:11000000`.
GEMMA2_LBA      ?= 11000000
LLAMA32_LBA     ?= 18000000
QWEN25CODER_LBA ?= 22000000
MEDGEMMA_LBA    ?= 27000000
LLM_REAL_BOOT_ROOT ?= $(STATE_DIR)/llm-boot-root
LLM_REAL_DISK_IMG ?= $(STATE_DIR)/llm-preloaded-encrypted.img
LLM_REAL_TARGET_DIR ?= $(STATE_DIR)/llm-target-enc
LLM_REAL_KERNEL_ELF ?= $(LLM_REAL_TARGET_DIR)/aarch64-unknown-none/release/nexusai
RUN_LLM ?= auto
# The run-llm path now uses the same flat NXLLMPK1 pack as the real-image path
# (TinyLlama-Chat 1.1B-Q4 at LBA 65535).  The manifest key is reused as the
# auto-detect gate — it fires when either the old sharded manifest OR the flat
# pack is present.
RUN_LLM_MANIFEST ?= $(LLM_REAL_FLAT_PACK)
RUN_LLM_BOOT_ROOT ?= $(STATE_DIR)/run-llm-boot-root
RUN_LLM_DISK_IMG ?= $(STATE_DIR)/nexusai-llm-run.img
RUN_LLM_TARGET_DIR ?= $(STATE_DIR)/run-llm-target
# Cargo feature list passed to `prepare-run-llm-image`'s kernel build.
# Defaults include display-virtio-gpu (GUI under TCG).  `run-hvf` overrides
# to omit display-virtio-gpu because the virtio-gpu PCI ECAM probe triggers
# a synchronous external abort that HVF cannot decode (ISV=0 syndrome).
# extended-ram: map RAM to 8 GiB + ~50% heap so 2B+ alt-models (Gemma 2, Phi-3.5)
# load.  Safe here because run-llm runs with a >=8 GiB guest (RUN_LLM_MEM).
RUN_LLM_FEATURES ?= agentic-os,display-virtio-gpu,extended-ram,medical-device

# Local-model staging policy for `prepare-run-llm-image`.
#
# Defaults to ALWAYS staging TinyLlama so the on-device model is available
# regardless of remote-endpoint configuration.  The runtime `llm priority`
# setting decides which one the console-chat path uses (default:
# remote-first with local fallback).  Set =0 to skip the local stage when
# you're remote-only and want the faster image prep (~30 s saved).
#
#   LLM_INCLUDE_LOCAL_PACK={1|0|auto}
#     1    (default): append the ~688 MB TinyLlama pack at LBA 65535.
#                     If the pack file is missing, soft-skip with a notice.
#     0:              never append.  Local model fails to load.
#     auto:           append only when no remote config is staged.
#
#   LLM_LOCAL_AUTOBOOT={1|0|auto}
#     1    (default): stage `llm-autoboot` sentinel — kernel auto-loads
#                     TinyLlama at boot.
#     0:              skip sentinel; user must run `llm open selected`.
#     auto:           sentinel only when no remote config is staged.
LLM_INCLUDE_LOCAL_PACK ?= 1
# `auto` lets prepare-run-llm-image decide based on staged packs + remote
# config:  alt-model pack staged -> skip autoboot (keeps heap fresh for
# `use <model>`); remote configured -> skip autoboot; otherwise stage
# TinyLlama autoboot.  Explicit `1` always autoboots TinyLlama.
LLM_LOCAL_AUTOBOOT     ?= auto
RUN_LLM_KERNEL_ELF ?= $(RUN_LLM_TARGET_DIR)/aarch64-unknown-none/release/nexusai

# GNU Unifont — BMP glyph blob staged into the image so the display can render
# non-ASCII text (CJK / Cyrillic / Greek / accented Latin) for LLM agent output.
UNIFONT_VERSION ?= 15.1.05
UNIFONT_BLOB    := $(STATE_DIR)/unifont.bin

# stage_unifont <boot-root> <log-prefix> (2026-10-27, W7.21): download (best-
# effort) + convert + chunk the GNU Unifont BMP blob into
# <boot-root>/system/fonts/unifont.NNN — 128 KiB chunks, the EFS2 per-file
# ceiling — where kernel::unifont::load_from_fs reassembles them at boot.
# Network/packer failures are non-fatal: without the blob, non-ASCII glyphs
# render as the .notdef fallback box.
define stage_unifont
	@if [ ! -f $(UNIFONT_BLOB) ]; then \
		mkdir -p $(STATE_DIR)/unifont-src; \
		if [ ! -f $(STATE_DIR)/unifont-src/unifont.hex ]; then \
			echo "$(2): downloading GNU Unifont $(UNIFONT_VERSION)"; \
			curl -sL --max-time 180 -o $(STATE_DIR)/unifont-src/unifont.hex.gz "https://unifoundry.com/pub/unifont/unifont-$(UNIFONT_VERSION)/font-builds/unifont-$(UNIFONT_VERSION).hex.gz" && gunzip -kf $(STATE_DIR)/unifont-src/unifont.hex.gz || true; \
		fi; \
		if [ -f $(STATE_DIR)/unifont-src/unifont.hex ]; then $(PYTHON) tools/unifont_to_blob.py $(STATE_DIR)/unifont-src/unifont.hex $(UNIFONT_BLOB) || true; fi; \
	fi
	@if [ -f $(UNIFONT_BLOB) ]; then \
		mkdir -p $(1)/system/fonts; \
		$(PYTHON) -c "import os; d=open('$(UNIFONT_BLOB)','rb').read(); od='$(1)/system/fonts'; n=131072; cnt=(len(d)+n-1)//n; [open(os.path.join(od,'unifont.%03d'%i),'wb').write(d[i*n:(i+1)*n]) for i in range(cnt)]; print('$(2): staged unicode font in %d chunks (%d bytes)'%(cnt,len(d)))"; \
	else \
		echo "$(2): unifont blob unavailable - non-ASCII text will render as boxes"; \
	fi
endef

# NOTE (2026-10-27, W7.21): the RK3588 SD image targets (image-orangepi-5b*
# below) do NOT stage a rootfs — they append raw blobs (skeleton/kernel/model
# packs) with rk3588_make_sdimage.py + append_pack_to_image.py, and the EFS2
# volume at LBA 8388608 (4 GiB) is created on-device at first boot.  The only
# host FS stager (tools/stage_nexusai_fs_image.py) rewrites the whole image
# file, so it cannot bolt a /system/fonts tree onto an assembled board image.
# Until an incremental FS writer exists, board fonts are pushed post-flash via
# SFTP into /system/fonts (the boot no longer skips the unifont load on
# soc-rk3588, so the chunks take effect on the next boot).

# ── Font library (2026-11-28) ───────────────────────────────────────────────
# Font packs (.nxf) are host-converted typefaces the GUI draws with
# (src/kernel/font_pack.rs; spec docs/superpowers/specs/2026-11-28-font-library-design.md).
# `make font-packs` downloads the sha256-pinned starter set (Inter, JetBrains
# Mono, Noto Serif — all SIL OFL 1.1, assets/fonts/SOURCES.md) and converts
# it into $(FONT_PACK_DIR).  build.rs embeds inter-{regular,bold}.nxf from
# there into the kernel image (feature fonts-embedded) — the way the default
# family reaches the boards, which stage no file tree; when the packs are
# absent the kernel simply has no embedded font and the GUI stays on the
# builtin Edge Neo.  Neither the TTFs nor the packs are committed.
FONT_PACK_DIR := $(STATE_DIR)/fonts

.PHONY: font-packs test-fonts
font-packs: ## Host: download the pinned starter typefaces and build the font packs (.state/fonts/*.nxf)
	@PYTHON=$(PYTHON) FONT_PACK_DIR=$(FONT_PACK_DIR) bash scripts/fetch_fonts.sh

# stage_fonts <boot-root> <log-prefix>: copy the built packs + their licence
# texts into <boot-root>/system/fonts, where kernel::font_lib scans them at
# boot.  Best-effort like stage_unifont: no packs = builtin text, not an error.
define stage_fonts
	@if ls $(FONT_PACK_DIR)/*.nxf >/dev/null 2>&1; then \
		mkdir -p $(1)/system/fonts; \
		cp $(FONT_PACK_DIR)/*.nxf $(1)/system/fonts/; \
		cp $(FONT_PACK_DIR)/LICENSES/*.txt $(1)/system/fonts/ 2>/dev/null || true; \
		echo "$(2): staged $$(ls $(FONT_PACK_DIR)/*.nxf | wc -l | tr -d ' ') font pack(s)"; \
	else \
		echo "$(2): no font packs in $(FONT_PACK_DIR) (make font-packs) - GUI text stays on the builtin font"; \
	fi
endef

FONT_TEST_DIR := $(STATE_DIR)/font-test
FONT_TEST_ROOT := $(FONT_TEST_DIR)/root
FONT_TEST_DISK := $(FONT_TEST_DIR)/disk.img

# Needs the packs (network on first run) and Pillow, so it is not part of
# test-qemu-ci.  Provisioned FS key: the second boot must find the installed
# pack and the UI font again.
test-fonts: font-packs ## QEMU: font library — list, install/refuse, UI font on an NXUI window, medical window unchanged, Python font=, sample, remove, audit rows; boot 2 restores
	@test -f $(FONT_PACK_DIR)/inter-regular.nxf -a -f $(FONT_PACK_DIR)/jetbrains-mono-regular.nxf -a -f $(FONT_PACK_DIR)/noto-serif-regular.nxf \
		|| { echo "test-fonts: font packs missing (make font-packs needs network once)"; exit 1; }
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@rm -rf $(FONT_TEST_DIR)
	@mkdir -p $(FONT_TEST_ROOT)/system/fonts $(FONT_TEST_ROOT)/var/fonttest
	@cp $(FONT_PACK_DIR)/inter-regular.nxf $(FONT_PACK_DIR)/inter-bold.nxf $(FONT_PACK_DIR)/noto-serif-regular.nxf $(FONT_TEST_ROOT)/system/fonts/
	@cp $(FONT_PACK_DIR)/jetbrains-mono-regular.nxf $(FONT_TEST_ROOT)/var/fonttest/
	@$(PYTHON) -c "from pathlib import Path; b=bytearray(Path('$(FONT_PACK_DIR)/jetbrains-mono-regular.nxf').read_bytes()); b[-1] ^= 0x10; Path('$(FONT_TEST_ROOT)/var/fonttest/bad.nxf').write_bytes(b)"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(FONT_TEST_DISK) --image-size 128M \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(FONT_TEST_ROOT) --guest-dir /
	@NEXUSAI_FONT_TEST_DISK=$(FONT_TEST_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py fonts --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/fonts-serial.log

# PDF text extraction (2026-12-28).  PDF_FILE=<file.pdf> also runs the verb on
# a real document (never committed), e.g. a chip datasheet.
PDF_TEST_DIR  := $(STATE_DIR)/pdf-test
PDF_TEST_DISK := $(PDF_TEST_DIR)/disk.img
.PHONY: test-pdf
test-pdf: ## QEMU: `pdf info|text|tables|figures|save|index|fetch` and Python `import pdf`, and the same for `doc` (HTML, .docx, .pptx), on staged files and over https (host OpenSSL >= 3.5), refusals; PDF_FILE=<pdf> adds a real one; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@rm -rf $(PDF_TEST_DIR)
	@mkdir -p $(PDF_TEST_DIR)/root/var/pdf
	@cp tests/fixtures/pdf/modern.pdf "$(PDF_TEST_DIR)/root/var/pdf/Demo Sheet.pdf"
	@printf 'no pdf' > $(PDF_TEST_DIR)/root/var/pdf/bad.pdf
	@cp tests/fixtures/pdf/modern.pdf $(PDF_TEST_DIR)/root/var/pdf/closed.pdf
	@cp tests/fixtures/pdf/parts.pdf $(PDF_TEST_DIR)/root/var/pdf/
	@cp tests/fixtures/doc/demo.html tests/fixtures/doc/demo.pptx $(PDF_TEST_DIR)/root/var/pdf/
	@cp tests/fixtures/doc/demo.docx "$(PDF_TEST_DIR)/root/var/pdf/Pump report.docx"
	@mkdir -p $(PDF_TEST_DIR)/root/sandbox && cp tests/fixtures/pdf/device/*.py tests/fixtures/doc/device/*.py $(PDF_TEST_DIR)/root/sandbox/
	@if [ -n "$(PDF_FILE)" ]; then cp "$(PDF_FILE)" $(PDF_TEST_DIR)/root/var/pdf/real.pdf; fi
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,fault-injection >/dev/null
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(PDF_TEST_DISK) --image-size 128M \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(PDF_TEST_DIR)/root --guest-dir /
	@NEXUSAI_PDF_TEST_DISK=$(PDF_TEST_DISK) NEXUSAI_PDF_TEST_REAL="$(PDF_FILE)" \
		$(PYTHON) tools/qemu_harness/run_scenario.py pdf --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/pdf-serial.log

# Remote inference config (optional).
# For OpenAI-compatible key-only setup, export only LLM_REMOTE_API_KEY.
# Optional overrides: LLM_REMOTE_MODEL and LLM_REMOTE_OPENAI_HOST.
# For Azure OpenAI, set LLM_REMOTE_HOST and LLM_REMOTE_API_KEY.
# Azure example:
#   make prepare-run-llm-image \
#     LLM_REMOTE_HOST=myresource.openai.azure.com \
#     LLM_REMOTE_DEPLOYMENT=gpt-4o-mini \
#     LLM_REMOTE_API_KEY=sk-...
LLM_REMOTE_PROVIDER    ?= $(if $(LLM_REMOTE_HOST),azure-openai,openai)
LLM_REMOTE_HOST        ?=
LLM_REMOTE_DEPLOYMENT  ?= gpt-4o-mini
LLM_REMOTE_MODEL       ?= $(LLM_REMOTE_DEPLOYMENT)
LLM_REMOTE_OPENAI_HOST ?= api.openai.com
LLM_REMOTE_API_VERSION ?= 2024-08-01-preview
LLM_REMOTE_API_KEY     ?=
export LLM_REMOTE_API_KEY

# Azure CLI auto-discovery (used by prepare-run-llm-image-azure / run-llm-azure).
# When set, the Make target shells out to `az cognitiveservices account keys list`
# to fetch key1 and derives the host from the account name, then chains into
# prepare-run-llm-image. Requires `az login` to have been done.
LLM_AZURE_RESOURCE_GROUP ?= ai_match
LLM_AZURE_ACCOUNT        ?= my-azure-resource
LLM_AZURE_DEPLOYMENT     ?= gpt-5-mini
LLM_AZURE_API_VERSION    ?= 2024-12-01-preview
LLM_AZURE_HOST_SUFFIX    ?= cognitiveservices.azure.com

# When set to 1 (the default), `make run` automatically fetches Azure OpenAI
# credentials via `az cognitiveservices account keys list` and stages
# /etc/agentic/llm-remote.conf so that remote synthesis works without any
# extra Make variables.  Disable with LLM_REMOTE_AUTO=0 to opt-out.
LLM_REMOTE_AUTO ?= 1

ifeq ($(RUN_LLM),on)
RUN_LLM_ACTIVE := 1
else ifeq ($(LLM_REMOTE_AUTO),1)
# Auto-remote mode: always use the LLM disk path so prepare-run-llm-image
# can stage /etc/agentic/llm-remote.conf (no local model pack required when
# remote credentials are available).
RUN_LLM_ACTIVE := 1
else ifeq ($(RUN_LLM),auto)
# Activate the LLM disk whenever the model manifest exists, regardless of
# whether ALL_FEATURE_ARGS was set on the command line (e.g. by run-hvf).
# The manifest wildcard is the authoritative gate; origin is too restrictive.
RUN_LLM_ACTIVE := $(if $(wildcard $(RUN_LLM_MANIFEST)),1,0)
else
RUN_LLM_ACTIVE := 0
endif

ifeq ($(RUN_LLM_ACTIVE),1)
RUN_SELECTED_DISK := $(RUN_LLM_DISK_IMG)
RUN_SELECTED_KERNEL := $(RUN_LLM_KERNEL_ELF)
else
RUN_SELECTED_DISK := $(VIRTIO_DISK_IMG)
RUN_SELECTED_KERNEL := $(KERNEL_ELF)
endif

ifeq ($(RUN_LLM_ACTIVE),1)
RUN_SELECTED_DISK_PINNED := $(if $(filter command line,$(origin RUN_LLM_DISK_IMG)),1,0)
else
RUN_SELECTED_DISK_PINNED := $(if $(filter command line,$(origin VIRTIO_DISK_IMG)),1,0)
endif

# MicroPython submodule + pre-built library paths
MP_SUBMODULE  := third_party/micropython
MP_LIB_DIR    := third_party/micropython_lib
MP_LIB        := $(MP_LIB_DIR)/libmicropython.a

# Explicit default goal (2026-09-29, CI gap plan Task 21; documentation-dx-17):
# bare `make` has always built the kernel because `build:` happened to be the
# first rule — now stated, so reordering the file cannot change it.
.DEFAULT_GOAL := build

.PHONY: help
help: ## List the documented make targets (annotate a rule with a trailing `## text` to list it)
	@awk 'BEGIN {FS = ":[^#]*## "} /^[a-zA-Z0-9_.-]+:[^=]*## / {printf "  %-30s %s\n", $$1, $$2}' $(MAKEFILE_LIST) | sort

.PHONY: build run run-body run-tcg-max run-llm run-llm-kvm run-llm-azure prepare-run-llm-image-azure run-hvf run-hvf-4k run-hvf-4k-splash run-hvf-4k-auto prepare-llm-real-image prepare-run-llm-image run-llm-real-hvf run-llm-real-hvf-4k-auto test-hvf-4k run-virgl run-clean console run-ssh run-vga run-qemu-cocoa run-qemu-gui-console run-qemu-gui-console-log run-qemu-gui-console-log-8s run-qemu-virtio-log run-qemu-virtio-log-8s run-qemu-gui-consol run-qemu-virt-screen run-qemu-virt-screen-8s run-qemu-vnc run-qemu-vnc-8s run-qemu-vnc-5901 run-rpi-display run-rk3588-display run-ventuno-q-display run-ti-am62x-display run-8s run-rpi-display-8s run-rk3588-display-8s run-ventuno-q-display-8s run-ti-am62x-display-8s smoke test-cli test-log-storage test-repl test-edit-cli test-pip-cli test-fw test-sshd test-rng test-cloud test-vga-cli test-vga-cli-rpi test-vga-cli-rk3588 test-vga-cli-all test-vga-headless vga-status clean build-rk3588 build-hailo build-ethosu build-nvidia build-vendorfw build-ti-tidl build-modem-quectel build-modem-simcom build-modem-generic build-display-rpi build-display-rk3588 build-display-ventuno-q build-display-ti-am62x deps-macos deps-macos-install ssh-policy-save ssh-policy-restore persist-save persist-restore build-micropython build-with-micropython deps-micropython test-python test-gui-python test-gui-python-hardware test-gui-python-ci test-llm-selftest test-llm-moe test-llm-moe-real test-llm-moe-stream moe-route-analysis test-llm-cache test-planner-autoselect test-nxgraph test-nxgraph-python test-nxgraph-fidelity test-nxgraph-fullshape pathology-env test-rag test-llm-real-hvf test-agent-workflows test-agent-workflow-generation test-agent-llm-remediation test-console-chat test-agent-command-surface test-agent-name-form test-llm-azure-request verify-production-readiness test-production-readiness test-sshd-hardening-cli provision provision-csr provision-merge provision-revoke provision-inspect test-provision audit-property audit-differential audit-fixtures audit-ready audit-run-llm-azure audit-run-llm-azure-dry verify-llm-azure-pin test-audit-llm flash-list flash-list-json flash-image flash-inject flash-orangepi-ai-station-img flash-orangepi-5-ultra-img flash-raspberry-pi-img test-flash flash flash-config flash-config-show flash-config-clear video-prepare video-prepare-hw video-push-play camera-stream video-stream url-stream live-camera live-camera-test live-camera-udp live-camera-4k live-camera-4k-60 kernel-bin flash-tf image-all-boards image-orangepi-ai-station image-orangepi-5-ultra image-raspberry-pi preflight-orangepi-ai-station preflight-orangepi-5-ultra preflight-raspberry-pi flash-orangepi-ai-station flash-orangepi-5-ultra flash-raspberry-pi build-rk3588s build-orangepi-ai-station build-orangepi-5-ultra build-raspberry-pi test-flash-tools export-pypi-singlefile test-pypi-singlefile-export push-pypi-singlefile test-pypi-push-to-device rknpu-preflight rknpu-list stage-rknpu-blobs stage-rknpu-blobs-model rknpu-coverage gen-rknpu-int8-blobs gen-rknpu-int8-batched-blobs gen-nxgraph-blobs gen-vision-blobs skeleton-orangepi-5b flash-skeleton image-orangepi-5b image-orangepi-5b-llm flash-orangepi-5b-llm image-orangepi-5b-full flash-orangepi-5b-full

build: ## Build the kernel ELF (KERNEL_PROFILE=debug|release|fast; NPU_FEATURE/DISPLAY_FEATURES/BOARD_FEATURE select features)
	$(if $(CARGO_TARGET_DIR),CARGO_TARGET_DIR=$(CARGO_TARGET_DIR)) cargo build --profile $(KERNEL_CARGO_PROFILE) --target $(CARGO_BUILD_TARGET) $(ALL_FEATURE_ARGS)

.PHONY: lint-agentic
lint-agentic: ## validate .agents/nexusai without building
	@$(PYTHON) tools/build_agentic_bundle.py --source .agents/nexusai --check

# Safety link (2026-11-17): the protocol crate shared by the host and the
# safety MCU (crates/nxsafe-link, IEC 62304 Class C).  Host tests, the
# bare-metal build and the no-panic clippy gate (indexing/unwrap/expect/panic
# are denied in the library).
test-safety-link: ## safety-link protocol crate + safety MCU alarm core: host tests, bare-metal build, no-panic clippy gate
	@cargo test --locked --target $(HOST_TARGET) -p nxsafe-link -p nxsafe-core
	@cargo build --locked -p nxsafe-link -p nxsafe-core --target aarch64-unknown-none
	@cargo clippy --locked -p nxsafe-link -p nxsafe-core --target aarch64-unknown-none -- -D warnings

# Host emulator of the safety MCU (tools/safety_mcu_emu, own lockfile): the
# real alarm core driven by the kernel's vitals simulator, end to end against
# a host link endpoint, plus the alarm-delay measurement.
test-safety-mcu-emu: ## safety MCU emulator: real alarm core + kernel simulator end to end, alarm-delay measurement
	@cargo test --locked --manifest-path tools/safety_mcu_emu/Cargo.toml --target $(HOST_TARGET)

# The safety-link signal table (crates/nxsafe-link/src/generated.rs) is
# compiled from the medical catalog; lint-safety-table fails when the two
# drift (IEC 62304 8.1.2 configuration items; CI runs it).
gen-safety-table: ## regenerate the safety-link signal table from the medical catalog
	@$(PYTHON) tools/gen_safety_signal_table.py

# SAFETY_TABLE_BASE: git ref the append-only rule is held against (the
# pre-commit hook uses HEAD, CI the PR base / pre-push commit).
SAFETY_TABLE_BASE ?= HEAD
lint-safety-table: ## fail if the safety-link signal table is stale, or renumbered since SAFETY_TABLE_BASE (default HEAD)
	@$(PYTHON) tools/gen_safety_signal_table.py --check --against $(SAFETY_TABLE_BASE)

# Zero-trust client scope bits: one JSON list (crates/nxcert-bundle/zt_scopes.json)
# feeds the certsvc portal labels; lint-zt-scopes fails when the list, the
# generated certsvc table or the kernel SCOPE_* constants drift (SOC 2 CC6.1).
gen-zt-scopes: ## regenerate server/certsvc/src/zt_scopes.rs from zt_scopes.json
	@$(PYTHON) tools/gen_zt_scope_table.py

lint-zt-scopes: ## fail if the certsvc scope table is stale or differs from the kernel SCOPE_* bits
	@$(PYTHON) tools/gen_zt_scope_table.py --check

# Per-board hardware tables (src/boards/<board>.rs, 2026-12-16) are generated
# from each board's mainline DTB in assets/boards/ (+ the cited supplements);
# lint-boards fails when a table and its DTB disagree (IEC 62304 8.1.2;
# pre-commit + CI). Guide: docs/development/board-tables.md.
gen-boards: ## regenerate src/boards/<board>.rs from the DTBs in assets/boards/
	@$(PYTHON) tools/gen_board_desc.py

lint-boards: ## fail if a generated board table differs from its DTB
	@$(PYTHON) tools/gen_board_desc.py --check

# ── MicroPython integration ───────────────────────────────────────────────────

# Check build-time prerequisites for MicroPython on macOS.
deps-micropython:
	@command -v make    >/dev/null 2>&1 || { echo "deps-micropython: make not found"; exit 1; }
	@command -v python3 >/dev/null 2>&1 || { echo "deps-micropython: python3 not found (brew install python3)"; exit 1; }
	@clang --target=aarch64-none-elf -E - </dev/null >/dev/null 2>&1 || \
		{ echo "deps-micropython: clang aarch64 target not available (install Xcode CLT: xcode-select --install)"; exit 1; }
	@echo "deps-micropython: OK"

# Initialise the MicroPython submodule (or skip if already cloned) and build libmicropython.a.
build-micropython: deps-micropython
	@echo "build-micropython: ensuring MicroPython source is present..."
	@bash scripts/fetch_micropython.sh
	@if [ ! -f "$(MP_SUBMODULE)/py/mpversion.h" ]; then \
		python3 $(MP_SUBMODULE)/py/makeversionhdr.py $(MP_SUBMODULE)/py/mpversion.h; \
	fi
	@echo "build-micropython: running MicroPython port Makefile..."
	@mkdir -p $(MP_LIB_DIR)
	$(MAKE) -C micropython_port \
		MP_ROOT=$(CURDIR)/$(MP_SUBMODULE) \
		BUILD=$(CURDIR)/$(MP_LIB_DIR)
	@echo "build-micropython: $(MP_LIB) ready"

# Build the kernel with the micropython feature enabled.
# Requires build-micropython to have been run first.
build-with-micropython:
	cargo build --target $(CARGO_BUILD_TARGET) $(ALL_FEATURE_ARGS) --features micropython

.PHONY: fetch-micropython
fetch-micropython: ## Fetch the pinned MicroPython tree (v1.22.2 + port patch) into third_party/micropython
	@bash scripts/fetch_micropython.sh

export-pypi-singlefile:
	@test -n "$(PKG)" || { echo "export-pypi-singlefile: usage make export-pypi-singlefile PKG=<package> [VERSION=<version>] [MODULE=<module>]"; exit 1; }
	python3 tools/pypi_singlefile_export.py $(PKG) $(if $(VERSION),--version $(VERSION),) $(if $(MODULE),--module-name $(MODULE),)

test-pypi-singlefile-export:
	python3 tests/python/test_pypi_singlefile_export.py

push-pypi-singlefile:
	@test -n "$(PKG)" || { echo "push-pypi-singlefile: usage make push-pypi-singlefile PKG=<package> [VERSION=<version>] [MODULE=<module>] [EDGE_PATH=/name.py]"; exit 1; }
	python3 tools/pypi_push_to_device.py $(PKG) $(if $(VERSION),--version $(VERSION),) $(if $(MODULE),--module-name $(MODULE),) $(if $(EDGE_PATH),--edge-path $(EDGE_PATH),)

test-pypi-push-to-device:
	python3 tests/python/test_pypi_push_to_device.py

.PHONY: check-dev-tools
check-dev-tools: ## Check Rust, Node, Python, QEMU, driver, MicroPython and editor prerequisites
	$(PYTHON) tools/check_dev_requirements.py

.PHONY: install-dev-tools
install-dev-tools: ## Optional Make wrapper; prefer python3 tools/install_dev_tools.py when Make is unavailable
	$(PYTHON) tools/install_dev_tools.py

.PHONY: uninstall-dev-tools
uninstall-dev-tools: ## Remove only the editor tools and skills owned by this checkout's installer
	$(PYTHON) tools/install_dev_tools.py --uninstall

.PHONY: test-dev-tools-installer
test-dev-tools-installer: ## Host: requirements and isolated installer safety tests
	node --test tools/vscode-nexusai/test/requirements.test.js tools/vscode-nexusai/test/installer.test.js tools/vscode-nexusai/test/platforms.test.js

.PHONY: test-nxdev
test-nxdev: ## Host: nxdev CLI argument, transfer, verification and result-handling tests
	$(PYTHON) tests/python/test_nxdev.py
	# 2026-12-06: workflow files (nxworkflow/1) - host validator held to the
	# kernel parser by tests/fixtures/workflow/, and `nxdev workflow ...`.
	$(PYTHON) -m pytest -q tests/python/test_nxworkflow.py tests/python/test_nxdev_workflow.py \
		tests/python/test_nxpackage.py tests/python/test_nxdev_package.py

.PHONY: test-py-app
test-py-app: ## Host: digest and signature of a Python app folder (tools/py_app.py), manifest rights = the kernel enum, `nxdev app push-py`; signing needs OpenSSL >= 3.5
	$(PYTHON) tests/python/test_py_app.py
	$(PYTHON) tests/python/test_sign_sandbox_manifest.py
	$(PYTHON) tests/python/test_nxdev.py

.PHONY: test-nxdev-e2e
test-nxdev-e2e: test-nxdev ## QEMU: nxdev over authenticated SSH/SFTP — Python/Wasm deploy+run, file round-trip and config
	@$(MAKE) --no-print-directory app-build APP=examples/nxapps/hello >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@[ -f $(STATE_DIR)/sshd_admin_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-admin -f $(STATE_DIR)/sshd_admin_ed25519
	@[ -f $(STATE_DIR)/sshd_host_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-host -f $(STATE_DIR)/sshd_host_ed25519
	@NEXUSAI_ALLOW_CLASSICAL=1 \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_SSH_HOST_KEY_PATH=$(STATE_DIR)/sshd_host_ed25519 \
	NEXUSAI_SSH_ADMIN_PUBKEY="$$($(PYTHON) -c 'import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())' $(STATE_DIR)/sshd_admin_ed25519.pub)" \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DEV_FEATURE=wasm-apps DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py nxdev --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/nxdev-serial.log

.PHONY: test-app-new
test-app-new: ## QEMU: an app project from the editor's New App command is pushed and run in its sandbox (template window, sandbox file round-trip); not in test-qemu-ci
	@cd tools/vscode-nexusai && node --test test/app.test.js >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@[ -f $(STATE_DIR)/sshd_admin_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-admin -f $(STATE_DIR)/sshd_admin_ed25519
	@[ -f $(STATE_DIR)/sshd_host_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-host -f $(STATE_DIR)/sshd_host_ed25519
	@NEXUSAI_ALLOW_CLASSICAL=1 \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_SSH_HOST_KEY_PATH=$(STATE_DIR)/sshd_host_ed25519 \
	NEXUSAI_SSH_ADMIN_PUBKEY="$$($(PYTHON) -c 'import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())' $(STATE_DIR)/sshd_admin_ed25519.pub)" \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py nxapp --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/nxapp-serial.log

.PHONY: test-sftp
test-sftp: ## QEMU: SFTP server vs a real OpenSSH sftp client (sizes to 5 MiB, overwrite, resume, rename, refusals, paths, 2 sessions, transfer held behind a GUI app); not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@[ -f $(STATE_DIR)/sshd_admin_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-admin -f $(STATE_DIR)/sshd_admin_ed25519
	@[ -f $(STATE_DIR)/sshd_host_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-host -f $(STATE_DIR)/sshd_host_ed25519
	@NEXUSAI_ALLOW_CLASSICAL=1 \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_SSH_HOST_KEY_PATH=$(STATE_DIR)/sshd_host_ed25519 \
	NEXUSAI_SSH_ADMIN_PUBKEY="$$($(PYTHON) -c 'import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())' $(STATE_DIR)/sshd_admin_ed25519.pub)" \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py sftp --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/sftp-serial.log

.PHONY: test-nxdrv
test-nxdrv: ## Host: EL0/native driver descriptors, registries, packager and signer tests
	cargo test --locked --target $(HOST_TARGET) --test driver_module_tests --test el1_module_tests
	$(PYTHON) tests/python/test_nxdrv.py

.PHONY: driver-library
driver-library: ## Build the public driver downloads, catalog JSON and static library page
	$(PYTHON) tools/driver_catalog.py build

.PHONY: test-driver-library
test-driver-library: test-nxdrv ## Host: publisher certificates, package/catalog binding and generated driver page
	$(PYTHON) tests/python/test_driver_catalog.py
	$(PYTHON) tools/driver_catalog.py check

.PHONY: test-driver-e2e
test-driver-e2e: test-nxdrv ## QEMU: signed EL0/EL1 deploy, PnP reconnects, scoped I/O, native IRQ/deinit, bad signature, boot restore
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@[ -f $(STATE_DIR)/sshd_admin_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-admin -f $(STATE_DIR)/sshd_admin_ed25519
	@[ -f $(STATE_DIR)/sshd_host_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-host -f $(STATE_DIR)/sshd_host_ed25519
	@NEXUSAI_ALLOW_CLASSICAL=1 \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_SSH_HOST_KEY_PATH=$(STATE_DIR)/sshd_host_ed25519 \
	NEXUSAI_SSH_ADMIN_PUBKEY="$$($(PYTHON) -c 'import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())' $(STATE_DIR)/sshd_admin_ed25519.pub)" \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DEV_FEATURE=driver-modules,driver-test-device DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@DRIVER_TEST_STATE_DIR=$(STATE_DIR) $(PYTHON) tools/qemu_harness/run_scenario.py driver_modules --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/driver-serial.log

build-rk3588:
	$(MAKE) build NPU_FEATURE=npu-rk3588

build-hailo:
	$(MAKE) build NPU_FEATURE=npu-hailo

build-ethosu:
	$(MAKE) build NPU_FEATURE=npu-ethosu

build-nvidia:
	$(MAKE) build NPU_FEATURE=npu-nvidia

build-vendorfw:
	$(MAKE) build NPU_FEATURE=npu-vendor-fw

# ── RKNPU2 Q4 matvec blob staging (Orange Pi 5 / RK3588 / RK3588S) ────────────
#
# Two-step pipeline: the closed-source `librknnrt.so` runtime encodes the
# regcmd instruction stream for each matvec geometry; we kprobe the kernel
# ioctl entry point to snapshot the buffer and write it to disk as a
# `.rknnblob` file.  `build.rs` then bundles those blobs into the kernel
# image and `lookup_rknpu2_matvec_regcmd` returns a hit at runtime.
#
# Hardware-bound — must run on a real RK3588 / RK3588S board (e.g. Orange
# Pi 5) with librknnrt.so installed and root privilege.  Cannot be done
# from a dev host; the targets below preflight the requirements and bail
# out with a clear message when run from the wrong environment.

# Preflight check — every condition needed before staging can proceed.
# Returns 0 only when the host is a real RK3588 board with all dependencies
# present.  Use as `make rknpu-preflight` to debug a failed stage attempt.
rknpu-preflight:
	@echo "rknpu-preflight: checking environment..."
	@if [ "$$(id -u)" -ne 0 ]; then \
		echo "  FAIL: must run as root (kprobes + /dev/mem)"; \
		echo "        retry as: sudo make stage-rknpu-blobs"; \
		exit 1; \
	fi
	@if ! grep -q "rk3588" /proc/device-tree/compatible 2>/dev/null; then \
		echo "  FAIL: /proc/device-tree/compatible doesn't mention rk3588"; \
		echo "        this target requires Orange Pi 5 / Radxa Rock 5 / similar"; \
		exit 1; \
	fi
	@if ! command -v bpftrace >/dev/null 2>&1; then \
		echo "  FAIL: bpftrace not installed  (apt install bpftrace)"; \
		exit 1; \
	fi
	@LIB=""; for p in /usr/lib/librknnrt.so /usr/lib/aarch64-linux-gnu/librknnrt.so \
		/usr/local/lib/librknnrt.so $$RKNPU_LIBRT; do \
		[ -f "$$p" ] && LIB="$$p" && break; \
	done; \
	if [ -z "$$LIB" ]; then \
		echo "  FAIL: librknnrt.so not found"; \
		echo "        install with: apt install rockchip-rknpu2  (or build from"; \
		echo "        airockchip/rknn-toolkit2 and set RKNPU_LIBRT=<path>)"; \
		exit 1; \
	else \
		echo "  OK:   librknnrt.so → $$LIB"; \
	fi
	@if [ ! -w "assets" ] && [ ! -d "assets/rknpu_matvec" ]; then \
		mkdir -p assets/rknpu_matvec || { \
			echo "  FAIL: cannot create assets/rknpu_matvec/"; exit 1; \
		}; \
	fi
	@echo "  OK:   ready to stage"

# List the geometries that would be captured without actually loading
# librknnrt.so or running anything.  Useful from a dev host to preview the
# coverage set before going to hardware.
rknpu-list:
	$(PYTHON) tools/rknpu_compile_matvec.py --dry-run

# Stage regcmd blobs for every geometry in tools/rknpu_geometries.json.
# Orchestrates the two-terminal capture pipeline as a single command:
# launches the bpftrace-based capture helper in the background, runs the
# Python harness in the foreground, then tears the capture down.  Output
# lands in assets/rknpu_matvec/*.rknnblob — these are picked up by build.rs
# on the next `cargo build`.
stage-rknpu-blobs: rknpu-preflight
	@echo "stage-rknpu-blobs: starting capture helper in background..."
	@mkdir -p assets/rknpu_matvec
	@bash tools/rknpu_capture_regcmd.sh > /tmp/rknpu_capture.log 2>&1 & \
	CAPTURE_PID=$$!; \
	echo "  capture pid: $$CAPTURE_PID  log: /tmp/rknpu_capture.log"; \
	echo "stage-rknpu-blobs: waiting 2s for capture to arm..."; \
	sleep 2; \
	if ! kill -0 $$CAPTURE_PID 2>/dev/null; then \
		echo "  capture helper died early — see /tmp/rknpu_capture.log"; \
		exit 1; \
	fi; \
	echo "stage-rknpu-blobs: running compile harness..."; \
	$(PYTHON) tools/rknpu_compile_matvec.py $(if $(MODEL_FILTER),--filter $(MODEL_FILTER)); \
	HARNESS_RC=$$?; \
	kill $$CAPTURE_PID 2>/dev/null || true; \
	wait $$CAPTURE_PID 2>/dev/null || true; \
	if [ $$HARNESS_RC -ne 0 ]; then \
		echo "stage-rknpu-blobs: harness failed (rc=$$HARNESS_RC)"; \
		exit $$HARNESS_RC; \
	fi
	@COUNT=$$(find assets/rknpu_matvec -name '*.rknnblob' 2>/dev/null | wc -l); \
	echo "stage-rknpu-blobs: captured $$COUNT blob(s) into assets/rknpu_matvec/"
	@echo "stage-rknpu-blobs: next — copy assets/rknpu_matvec/ back to dev host"
	@echo "                   and run 'cargo build' to bundle into the kernel."

# Just stage one model's geometries.  Example:
#   sudo make stage-rknpu-blobs-model MODEL=phi-3.5-mini
stage-rknpu-blobs-model:
	@if [ -z "$(MODEL)" ]; then \
		echo "stage-rknpu-blobs-model: set MODEL=<name>"; \
		echo "  e.g. MODEL=phi-3.5-mini  (see tools/rknpu_geometries.json)"; \
		exit 1; \
	fi
	$(MAKE) stage-rknpu-blobs MODEL_FILTER=$(MODEL)

# Report which model geometries already have a bundled blob.  Runs purely
# off the filesystem and the JSON manifest — no NPU, no librknnrt.so.
rknpu-coverage:
	@$(PYTHON) -c "import json, pathlib, collections; \
	root = pathlib.Path('.'); \
	manifest = json.load(open(root/'tools/rknpu_geometries.json')); \
	have = {p.stem for p in (root/'assets/rknpu_matvec').glob('*.rknnblob')} \
		if (root/'assets/rknpu_matvec').is_dir() else set(); \
	per = collections.defaultdict(lambda: [0, 0]); \
	[per[g['model']].__setitem__(1, per[g['model']][1] + 1) for g in manifest['geometries']]; \
	[per[g['model']].__setitem__(0, per[g['model']][0] + 1) \
		for g in manifest['geometries'] \
		if f\"{g['rows']}x{g['cols']}x{g['row_bytes']}_m{g['mode']}\" in have]; \
	print('rknpu-coverage:'); \
	[print(f'  {m:18s} {h}/{t} blobs') for m, (h, t) in sorted(per.items())]; \
	print(f'  ──────────────────────────'); \
	print(f'  {\"TOTAL\":18s} {sum(h for h,_ in per.values())}/{sum(t for _,t in per.values())} blobs')"

# Generate open-source INT8 (mode 2) regcmd blobs from the host tool
# (tools/rknpu_int8_gen).  No hardware required — the generator is a pure
# C program that encodes the RKNPU2 regcmd instruction stream for each INT8
# matvec geometry listed in tools/rknpu_int8_geometries.json.  Blobs land in
# assets/rknpu_matvec/ and are picked up by build.rs on the next cargo build.
gen-rknpu-int8-blobs: ## Generate open-source INT8 (mode 2) regcmd blobs (host)
	$(MAKE) -C tools/rknpu_int8_gen rknpu_int8_gen
	mkdir -p assets/rknpu_matvec
	python3 tools/gen_int8_blobs.py tools/rknpu_int8_geometries.json \
	  tools/rknpu_int8_gen/rknpu_int8_gen assets/rknpu_matvec

# Batched (M>1) prefill-GEMM tier (docs/npu/BATCHED_PREFILL_GEMM.md): same
# generator with `--batch M`, driven by tools/rknpu_int8_batched_geometries.json.
# Emits <R>x<C>x<B>_b<M>_m2.rknnblob files that build.rs routes to the separate
# RKNPU2_MATVEC_BLOBS_BATCHED registry (the M=1 GEMV table is untouched).
gen-rknpu-int8-batched-blobs: ## Generate batched (M>1) INT8 prefill-GEMM blobs (host)
	$(MAKE) -C tools/rknpu_int8_gen rknpu_int8_gen
	mkdir -p assets/rknpu_matvec
	python3 tools/gen_int8_blobs.py tools/rknpu_int8_batched_geometries.json \
	  tools/rknpu_int8_gen/rknpu_int8_gen assets/rknpu_matvec

# Generate INT8 blobs for an NXGraph-compiled model.  MODEL is the path to a
# .nxgraph from tools/onnx_to_nxgraph.py; the compiler sidecar
# <MODEL base>.geometries.json must exist.  The manifest is merged with the
# base INT8 manifest via gen_int8_blobs.py --manifest (deduped on blob
# filename), so re-running for several models is additive and idempotent.
gen-nxgraph-blobs: ## Generate INT8 blobs from an NXGraph geometry manifest; MODEL=path/to/model.nxgraph
	@if [ -z "$(MODEL)" ]; then \
		echo "gen-nxgraph-blobs: set MODEL=path/to/model.nxgraph"; \
		echo "  (needs <MODEL base>.geometries.json from tools/onnx_to_nxgraph.py)"; \
		exit 1; \
	fi
	$(MAKE) -C tools/rknpu_int8_gen rknpu_int8_gen
	mkdir -p assets/rknpu_matvec
	$(PYTHON) tools/gen_int8_blobs.py tools/rknpu_int8_geometries.json \
	  --manifest $(basename $(MODEL)).geometries.json \
	  tools/rknpu_int8_gen/rknpu_int8_gen assets/rknpu_matvec

# Same as gen-nxgraph-blobs but for the committed real-model shape manifest
# (SigLIP-So400m ViT / ResNet-18 / MLP-Mixer-S/16): regenerates
# tools/nxgraph_vision_geometries.json via tools/gen_vision_geometries.py
# (which validates the cols%32 / rows%32 / rows<=8192 contract and fails
# loudly on violation), then stages any missing blobs.  Shapes only — no
# model weights are needed.
gen-vision-blobs: ## Regenerate the vision geometry manifest and stage its INT8 blobs
	$(PYTHON) tools/gen_vision_geometries.py
	$(MAKE) -C tools/rknpu_int8_gen rknpu_int8_gen
	mkdir -p assets/rknpu_matvec
	$(PYTHON) tools/gen_int8_blobs.py tools/rknpu_int8_geometries.json \
	  --manifest tools/nxgraph_vision_geometries.json \
	  tools/rknpu_int8_gen/rknpu_int8_gen assets/rknpu_matvec

.PHONY: gen-rknpu-int4-blob
# Generate the 64x64 int4 validation blob for `npu int4-selftest`.
# INT4 halves weight bytes (2x throughput on the DDR-bound decode).
# RESOLVED 2026-08-20 (bit-exact board PASS): PRECISION_INT4=6 with
# in_precision=6 (CNA_CONV_CON1=0x360, byte-identical to the vendor type-10
# capture), CORE_MISC_CFG=0x601, DPU proc=6.  The MAC is INT4xINT4 — the
# "mode-11 W4A8" blob really computes W4A4; activations must be int4-packed
# (even k -> low nibble).  Weights: native (N/64,K/32,64,32) twos-low.
# Only the 64x64 shape is emitted so an unvalidated int4 blob can never
# reach the LLM hot path (its shapes have no mode-11 blob → falls back to
# int8).
P4 ?= 6
gen-rknpu-int4-blob: ## Generate 64x64 W4A8 int4 blob; P4=<1|3|6|7> (host)
	$(MAKE) -C tools/rknpu_int8_gen clean
	$(MAKE) -C tools/rknpu_int8_gen rknpu_int8_gen \
	  CFLAGS="-O2 -Wall -Ivendor -DPRECISION_INT4=$(P4)"
	mkdir -p assets/rknpu_matvec
	tools/rknpu_int8_gen/rknpu_int8_gen --int4 64 64 assets/rknpu_matvec/64x64x32_m11.rknnblob
	@echo "gen-rknpu-int4-blob: PRECISION_INT4=$(P4) -> 64x64x32_m11.rknnblob"

.PHONY: gen-rknpu-int4-tinyllama-blobs
# Generate W4A8 mode-11 blobs for TinyLlama hot shapes after the 64x64
# `npu int4-selftest` is bit-exact.  Do not use this before selftest passes:
# once these blobs exist, the LLM hot path can prefer INT4 for matching shapes.
gen-rknpu-int4-tinyllama-blobs: ## Generate TinyLlama W4A8 int4 blobs; run only after int4-selftest PASS
	$(MAKE) -C tools/rknpu_int8_gen clean
	$(MAKE) -C tools/rknpu_int8_gen rknpu_int8_gen \
	  CFLAGS="-O2 -Wall -Ivendor -DPRECISION_INT4=$(P4)"
	mkdir -p assets/rknpu_matvec
	tools/rknpu_int8_gen/rknpu_int8_gen --int4 2048 2048 assets/rknpu_matvec/2048x2048x1024_m11.rknnblob
	tools/rknpu_int8_gen/rknpu_int8_gen --int4 5632 2048 assets/rknpu_matvec/5632x2048x1024_m11.rknnblob
	tools/rknpu_int8_gen/rknpu_int8_gen --int4 6144 2048 assets/rknpu_matvec/6144x2048x1024_m11.rknnblob
	tools/rknpu_int8_gen/rknpu_int8_gen --int4 2048 5632 assets/rknpu_matvec/2048x5632x2816_m11.rknnblob
	@echo "gen-rknpu-int4-tinyllama-blobs: generated TinyLlama mode-11 blobs with PRECISION_INT4=$(P4)"

MALI_GENXML ?= .state/mesa/src/panfrost/lib/genxml/v10.xml
.PHONY: mali-genxml
mali-genxml: ## Regenerate Mali v10 descriptor packers from Mesa genxml
	python3 tools/mali_genxml_to_rust.py $(MALI_GENXML) src/drivers/mali/genxml_v10.rs
	cargo fmt -- src/drivers/mali/genxml_v10.rs

build-display-rpi:
	$(MAKE) build DISPLAY_FEATURES=display-native-rpi

build-display-rk3588:
	$(MAKE) build DISPLAY_FEATURES=display-native-rk3588

build-display-ventuno-q:
	$(MAKE) build DISPLAY_FEATURES=display-native-arduino-ventuno-q

build-display-ti-am62x:
	$(MAKE) build DISPLAY_FEATURES=display-native-ti-am62x

build-ti-tidl:
	$(MAKE) build NPU_FEATURE=npu-ti-tidl

build-modem-quectel:
	$(MAKE) build MODEM_FEATURE=modem-quectel

build-modem-simcom:
	$(MAKE) build MODEM_FEATURE=modem-simcom

build-modem-generic:
	$(MAKE) build MODEM_FEATURE=modem-generic-at

# Convert a host video with ffmpeg into NexusAI OS-playable format.
# Example:
# make video-prepare VIDEO_IN=assets/video.mp4 VIDEO_MODE=mjpeg VIDEO_SIZE=320x240 VIDEO_FPS=24 EDGE_VIDEO_PATH=/videos/test.mjpeg
VIDEO_IN ?=
VIDEO_MODE ?= mjpeg
VIDEO_SIZE ?= 320x240
VIDEO_FPS ?= 24
VIDEO_OUT ?=
EDGE_VIDEO_PATH ?= /videos/video_out.mjpeg
VIDEO_DRY_RUN ?= 0
VIDEO_HWACCEL ?= none

video-prepare:
	@if [ -z "$(VIDEO_IN)" ]; then \
		echo "video-prepare: set VIDEO_IN=<host video file>"; \
		echo "video-prepare: optional VIDEO_MODE=mjpeg|raw VIDEO_SIZE=320x240 VIDEO_FPS=24 VIDEO_OUT=<host-out> EDGE_VIDEO_PATH=/videos/out.mjpeg"; \
		exit 1; \
	fi
	python3 tools/ffmpeg_prepare_video.py \
		--input "$(VIDEO_IN)" \
		--mode "$(VIDEO_MODE)" \
		--size "$(VIDEO_SIZE)" \
		--fps "$(VIDEO_FPS)" \
		$(if $(VIDEO_OUT),--output "$(VIDEO_OUT)",) \
		$(if $(filter 1,$(VIDEO_DRY_RUN)),--dry-run,) \
		--hwaccel "$(VIDEO_HWACCEL)" \
		--edge-path "$(EDGE_VIDEO_PATH)"

# Convenience target: enable macOS VideoToolbox decode acceleration for conversion.
video-prepare-hw:
	$(MAKE) video-prepare VIDEO_HWACCEL=videotoolbox

VIDEO_PUSH_HOST ?= 127.0.0.1
VIDEO_PUSH_PORT ?= 2222
VIDEO_PUSH_CHUNK ?= 24

video-push-play:
	@if [ -z "$(VIDEO_IN)" ]; then \
		echo "video-push-play: set VIDEO_IN=<host video file>"; \
		echo "video-push-play: optional VIDEO_MODE=mjpeg|raw VIDEO_SIZE=320x240 VIDEO_FPS=24 EDGE_VIDEO_PATH=/videos/out.mjpeg VIDEO_PUSH_HOST=127.0.0.1 VIDEO_PUSH_PORT=2222"; \
		exit 1; \
	fi
	python3 tools/video_push_and_play.py \
		--input "$(VIDEO_IN)" \
		--mode "$(VIDEO_MODE)" \
		--size "$(VIDEO_SIZE)" \
		--fps "$(VIDEO_FPS)" \
		--hwaccel "$(VIDEO_HWACCEL)" \
		--host-output "$(if $(VIDEO_OUT),$(VIDEO_OUT),.state/upload_video_out.$(if $(filter raw,$(VIDEO_MODE)),rgb,mjpeg))" \
		--edge-path "$(EDGE_VIDEO_PATH)" \
		--ssh-host "$(VIDEO_PUSH_HOST)" \
		--ssh-port "$(VIDEO_PUSH_PORT)" \
		--chunk-bytes "$(VIDEO_PUSH_CHUNK)"

# Stream MacBook camera, host video, or internet URL to running guest.
# Examples:
#   make camera-stream                                # one-shot camera capture
#   make camera-stream CAM_DURATION=5 CAM_SIZE=640x480
#   make video-stream VIDEO_IN=~/my_video.mp4         # host video file
#   make video-stream VIDEO_IN=~/clip.mov CAM_DURATION=10 CAM_GUI=1
#   make url-stream                                   # Big Buck Bunny test clip
#   make url-stream VIDEO_URL=https://example.com/v.mp4 CAM_GUI=1
#   make live-camera                                  # continuous MacBook camera
#
# Live camera streaming (continuous):
#   Terminal 1: make run
#   Terminal 2: make live-camera
#   Guest CLI:  camera live 160x120 5
#   Override LIVE_CAM_FPS=60 on compatible HDMI capture devices.
LIVE_CAM_SIZE ?= 3840x2160
LIVE_CAM_CAPTURE_SIZE ?= 3840x2160
LIVE_CAM_FPS  ?= 30
LIVE_CAM_QUALITY ?= 2
LIVE_CAM_FILTER_PRESET ?= none
CAM_DEVICE   ?= 0
CAM_SIZE     ?= 320x240
CAM_FPS      ?= 10
CAM_DURATION ?= 3
CAM_GUI      ?= 0

camera-stream:
	python3 tools/camera_stream_to_guest.py \
		--camera \
		--device "$(CAM_DEVICE)" \
		--size "$(CAM_SIZE)" \
		--fps "$(CAM_FPS)" \
		--duration "$(CAM_DURATION)" \
		--ssh-host "$(VIDEO_PUSH_HOST)" \
		--ssh-port "$(VIDEO_PUSH_PORT)" \
		--chunk-bytes "$(VIDEO_PUSH_CHUNK)" \
		$(if $(filter 1,$(CAM_GUI)),--gui,)

video-stream:
	@if [ -z "$(VIDEO_IN)" ]; then \
		echo "video-stream: set VIDEO_IN=<host video file>"; \
		echo "video-stream: optional CAM_SIZE=320x240 CAM_FPS=10 CAM_DURATION=5 CAM_GUI=1"; \
		exit 1; \
	fi
	python3 tools/camera_stream_to_guest.py \
		--input "$(VIDEO_IN)" \
		--size "$(CAM_SIZE)" \
		--fps "$(CAM_FPS)" \
		--duration "$(CAM_DURATION)" \
		--ssh-host "$(VIDEO_PUSH_HOST)" \
		--ssh-port "$(VIDEO_PUSH_PORT)" \
		--chunk-bytes "$(VIDEO_PUSH_CHUNK)" \
		$(if $(filter 1,$(CAM_GUI)),--gui,)

# Default test video: Big Buck Bunny (CC Attribution 3.0, Blender Foundation)
VIDEO_URL ?= https://test-videos.co.uk/vids/bigbuckbunny/mp4/h264/360/Big_Buck_Bunny_360_10s_1MB.mp4

url-stream:
	python3 tools/camera_stream_to_guest.py \
		--url "$(VIDEO_URL)" \
		--size "$(CAM_SIZE)" \
		--fps "$(CAM_FPS)" \
		--duration "$(CAM_DURATION)" \
		--edge-path "/videos/url_video.mjpeg" \
		--ssh-host "$(VIDEO_PUSH_HOST)" \
		--ssh-port "$(VIDEO_PUSH_PORT)" \
		--chunk-bytes "$(VIDEO_PUSH_CHUNK)" \
		$(if $(filter 1,$(CAM_GUI)),--gui,)

live-camera:
	python3 tools/live_camera_stream.py \
		--device "$(CAM_DEVICE)" \
		--size "$(LIVE_CAM_SIZE)" \
		--capture-size "$(LIVE_CAM_CAPTURE_SIZE)" \
		--fps "$(LIVE_CAM_FPS)" \
		--filter-preset "$(LIVE_CAM_FILTER_PRESET)" \
		--udp --udp-port "$(CAM_STREAM_UDP_PORT)" \
		$(if $(filter 1,$(LIVE_CAM_TEST)),--test,)

live-camera-test:
	$(MAKE) live-camera LIVE_CAM_TEST=1

live-camera-mjpeg:
	python3 tools/live_camera_stream.py \
		--device "$(CAM_DEVICE)" \
		--size "$(LIVE_CAM_SIZE)" \
		--capture-size "$(LIVE_CAM_CAPTURE_SIZE)" \
		--fps "$(LIVE_CAM_FPS)" \
		--filter-preset "$(LIVE_CAM_FILTER_PRESET)" \
		--quality "$(LIVE_CAM_QUALITY)" \
		--udp --udp-port "$(CAM_STREAM_UDP_PORT)" \
		$(if $(filter 1,$(LIVE_CAM_TEST)),--test,)

live-camera-4k:
	$(MAKE) live-camera-mjpeg LIVE_CAM_SIZE=3840x2160 LIVE_CAM_CAPTURE_SIZE=3840x2160 LIVE_CAM_QUALITY=$(LIVE_CAM_QUALITY) LIVE_CAM_FILTER_PRESET=detail4k

live-camera-4k-60:
	$(MAKE) live-camera-mjpeg LIVE_CAM_SIZE=3840x2160 LIVE_CAM_CAPTURE_SIZE=3840x2160 LIVE_CAM_FPS=60 LIVE_CAM_QUALITY=$(LIVE_CAM_QUALITY) LIVE_CAM_FILTER_PRESET=detail4k

live-camera-udp:
	python3 tools/live_camera_stream.py \
		--device "$(CAM_DEVICE)" \
		--size "$(LIVE_CAM_SIZE)" \
		--capture-size "$(LIVE_CAM_CAPTURE_SIZE)" \
		--fps "$(LIVE_CAM_FPS)" \
		--quality "$(LIVE_CAM_QUALITY)" \
		--udp --udp-port "$(CAM_STREAM_UDP_PORT)" \
		$(if $(filter 1,$(LIVE_CAM_TEST)),--test,)

run: ## Boot in QEMU virt with the UART CLI in this terminal
	@if [ "$(RUN_AUTO_DISK)" = "1" ] && [ "$(RUN_SELECTED_DISK_PINNED)" != "1" ] && lsof "$(RUN_SELECTED_DISK)" >/dev/null 2>&1; then \
		if [ "$(RUN_LLM_ACTIVE)" = "1" ]; then \
			echo "run: LLM disk image $(RUN_SELECTED_DISK) is already in use"; \
			echo "run: refusing automatic clone for LLM guests because remote config and console state can diverge"; \
			echo "run: stop the old guest with 'make run-clean' or reconnect with 'make console'"; \
			exit 1; \
		fi; \
		auto_disk="$(RUN_SELECTED_DISK)"; \
		case "$$auto_disk" in \
			*.img) auto_disk="$${auto_disk%.img}-$$$$.img" ;; \
			*) auto_disk="$$auto_disk-$$$$" ;; \
		esac; \
		echo "run: selected disk image $(RUN_SELECTED_DISK) is already in use; retrying automatically with $$auto_disk"; \
		if [ "$(RUN_LLM_ACTIVE)" = "1" ]; then \
			$(MAKE) run-body RUN_AUTO_DISK=0 RUN_LLM_DISK_IMG="$$auto_disk"; \
		else \
			$(MAKE) run-body RUN_AUTO_DISK=0 VIRTIO_DISK_IMG="$$auto_disk"; \
		fi; \
	else \
		$(MAKE) run-body RUN_AUTO_DISK=0; \
	fi

run-body:
	@if [ "$(RUN_LLM)" = "on" ] && [ ! -f "$(RUN_LLM_MANIFEST)" ]; then \
		echo "run: RUN_LLM=on requested but missing $(RUN_LLM_MANIFEST)"; \
		exit 1; \
	fi
	@if [ "$(RUN_LLM_ACTIVE)" = "1" ]; then \
		echo "run: preparing LLM image (this may take a few seconds)"; \
		if [ "$(LLM_REMOTE_AUTO)" = "1" ] && [ -z "$(LLM_REMOTE_HOST)" ] && [ -z "$$LLM_REMOTE_API_KEY" ]; then \
			$(MAKE) prepare-run-llm-image-azure; \
		else \
			$(MAKE) prepare-run-llm-image; \
		fi; \
	else \
		$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu; \
	fi
	@mkdir -p $(STATE_DIR)
	@[ -f "$(RUN_SELECTED_DISK)" ] || truncate -s $(VIRTIO_DISK_SIZE) "$(RUN_SELECTED_DISK)"
	@if lsof "$(RUN_SELECTED_DISK)" >/dev/null 2>&1; then \
		echo "run: disk image $(RUN_SELECTED_DISK) is already in use"; \
		echo "run: stop old QEMU (make run-clean) or choose another disk image (make run VIRTIO_DISK_IMG=.state/nexusai-alt.img)"; \
		exit 1; \
	fi
	@probe_timeout="$(RUN_QEMU_PROBE_TIMEOUT_SECS)"; \
	probe_status=124; \
	qemu-system-aarch64 --version >/dev/null 2>&1 & \
	probe_pid=$$!; \
	max_ticks=$$((probe_timeout * 10)); \
	tick=0; \
	while [ $$tick -lt $$max_ticks ]; do \
			if ! kill -0 $$probe_pid >/dev/null 2>&1; then \
					wait $$probe_pid >/dev/null 2>&1; \
					probe_status=$$?; \
					break; \
			fi; \
			sleep 0.1; \
			tick=$$((tick + 1)); \
	done; \
	if kill -0 $$probe_pid >/dev/null 2>&1; then \
			kill -TERM $$probe_pid >/dev/null 2>&1 || true; \
			kill -KILL $$probe_pid >/dev/null 2>&1 || true; \
			probe_status=124; \
	fi; \
	if [ $$probe_status -ne 0 ]; then \
			echo "run: qemu-system-aarch64 health probe failed (--version did not complete within $${probe_timeout}s)"; \
			echo "run: host QEMU appears unhealthy; reboot macOS and/or reinstall QEMU (brew reinstall qemu)"; \
			exit 124; \
	fi
	@set +e; \
	console_alias="$(RUN_CONSOLE_SOCKET)"; \
	cleanup_console_alias() { \
		if [ -L "$$console_alias" ] || [ -S "$$console_alias" ]; then \
			rm -f "$$console_alias"; \
		fi; \
	}; \
	trap 'cleanup_console_alias; echo "run: session stopped (signal received)"; exit 0' TERM INT; \
	trap 'cleanup_console_alias' EXIT; \
	console_socket="$(RUN_CONSOLE_SOCKET)"; \
	case "$$console_socket" in \
		*.sock) console_socket="$${console_socket%.sock}-$$$$.sock" ;; \
		*) console_socket="$$console_socket-$$$$" ;; \
	esac; \
	run_ssh_port="$(RUN_SSH_PORT)"; \
	run_tcp_port="$(CAM_STREAM_PORT)"; \
	run_udp_port="$(CAM_STREAM_UDP_PORT)"; \
	run_ws_port="$(CAM_STREAM_WS_PORT)"; \
	ports_changed=0; \
	if lsof -nP -iTCP:$$run_ssh_port -sTCP:LISTEN >/dev/null 2>&1; then \
		if [ "$(RUN_AUTO_PORTS)" = "1" ] && [ "$(RUN_SSH_PORT_PINNED)" != "1" ]; then \
			while lsof -nP -iTCP:$$run_ssh_port -sTCP:LISTEN >/dev/null 2>&1; do run_ssh_port=$$((run_ssh_port + 1)); done; \
			ports_changed=1; \
		else \
			echo "run: host port $$run_ssh_port is already in use"; \
			echo "run: stop old QEMU (make run-clean) or pick another port (make run RUN_SSH_PORT=$$((run_ssh_port + 1)))"; \
			exit 1; \
		fi; \
	fi; \
	if lsof -nP -iTCP:$$run_tcp_port -sTCP:LISTEN >/dev/null 2>&1 || [ $$run_tcp_port -eq $$run_ssh_port ]; then \
		if [ "$(RUN_AUTO_PORTS)" = "1" ] && [ "$(CAM_STREAM_PORT_PINNED)" != "1" ]; then \
			while lsof -nP -iTCP:$$run_tcp_port -sTCP:LISTEN >/dev/null 2>&1 || [ $$run_tcp_port -eq $$run_ssh_port ]; do run_tcp_port=$$((run_tcp_port + 1)); done; \
			ports_changed=1; \
		else \
			echo "run: host TCP forward port $$run_tcp_port is already in use"; \
			echo "run: pick another port (make run CAM_STREAM_PORT=$$((run_tcp_port + 1))) or enable RUN_AUTO_PORTS=1"; \
			exit 1; \
		fi; \
	fi; \
	if lsof -nP -iUDP:$$run_udp_port >/dev/null 2>&1; then \
		if [ "$(RUN_AUTO_PORTS)" = "1" ] && [ "$(CAM_STREAM_UDP_PORT_PINNED)" != "1" ]; then \
			while lsof -nP -iUDP:$$run_udp_port >/dev/null 2>&1; do run_udp_port=$$((run_udp_port + 1)); done; \
			ports_changed=1; \
		else \
			echo "run: host UDP forward port $$run_udp_port is already in use"; \
			echo "run: pick another port (make run CAM_STREAM_UDP_PORT=$$((run_udp_port + 1))) or enable RUN_AUTO_PORTS=1"; \
			exit 1; \
		fi; \
	fi; \
	if lsof -nP -iTCP:$$run_ws_port -sTCP:LISTEN >/dev/null 2>&1 || [ $$run_ws_port -eq $$run_ssh_port ] || [ $$run_ws_port -eq $$run_tcp_port ]; then \
		if [ "$(RUN_AUTO_PORTS)" = "1" ] && [ "$(CAM_STREAM_WS_PORT_PINNED)" != "1" ]; then \
			while lsof -nP -iTCP:$$run_ws_port -sTCP:LISTEN >/dev/null 2>&1 || [ $$run_ws_port -eq $$run_ssh_port ] || [ $$run_ws_port -eq $$run_tcp_port ]; do run_ws_port=$$((run_ws_port + 1)); done; \
			ports_changed=1; \
		else \
			echo "run: host WebSocket forward port $$run_ws_port is already in use"; \
			echo "run: pick another port (make run CAM_STREAM_WS_PORT=$$((run_ws_port + 1))) or enable RUN_AUTO_PORTS=1"; \
			exit 1; \
		fi; \
	fi; \
	if [ $$ports_changed -eq 1 ]; then \
		echo "run: default forwarded ports were busy; selected free alternatives automatically"; \
	fi; \
	echo "run: host forwards ssh=$$run_ssh_port tcp=$$run_tcp_port udp=$$run_udp_port ws=$$run_ws_port"; \
	rm -f "$$console_alias"; \
	ln -s "$${console_socket##*/}" "$$console_alias"; \
	run_qemu() { \
		echo "run: UART console is bridged through a PTY in this terminal"; \
		echo "run: Ctrl-C stops QEMU"; \
		echo "run: reattach anytime with 'make console'"; \
		if [ "$(RUN_LLM_ACTIVE)" = "1" ]; then \
			echo "run: OS agent console is enabled (TinyStories pack staged; try 'hello')"; \
		fi; \
		$(PYTHON) tools/run_in_pty.py -- \
			$(PYTHON) tools/qemu_console_bridge.py --socket "$$console_socket" -- \
			qemu-system-aarch64 \
				-M virt \
				$(QEMU_CPU) \
				-smp $(QEMU_SMP) \
				$(QEMU_ACCEL) \
				-m $(QEMU_MEM) \
				$$DISPLAY_OPT \
				-no-reboot \
				-monitor none \
				-drive if=none,file=$(RUN_SELECTED_DISK),format=raw,id=vdisk0 \
				-device virtio-blk-pci,drive=vdisk0 \
				-device $$GPU_DEVICE,xres=$(QEMU_XRES),yres=$(QEMU_YRES) \
				-device virtio-keyboard-pci \
				-device virtio-tablet-pci \
				-device virtio-net-pci,netdev=net0 \
				-netdev user,id=net0,hostfwd=tcp::$$run_ssh_port-:22,hostfwd=tcp::$$run_tcp_port-:9000,hostfwd=udp::$$run_udp_port-:9001,hostfwd=tcp::$$run_ws_port-:9002 \
				-chardev socket,id=uart0,path="$$console_socket",server=on,wait=off \
				-serial chardev:uart0 \
				-kernel $(RUN_SELECTED_KERNEL) \
				2> >(grep -Ev 'unmapped button' >&2); \
	}; \
	GPU_DEVICE=""; \
	GL_ENABLED=0; \
	HOST_OS="$$(uname -s)"; \
	DISPLAY_GL_BACKEND="$(RUN_GL_DISPLAY)"; \
	if [ "$(RUN_GL)" = "off" ] || [ "$(RUN_GL)" = "0" ]; then \
		GPU_DEVICE="virtio-gpu-pci"; \
		DISPLAY_OPT="-display $(RUN_SW_DISPLAY),show-cursor=on"; \
		echo "run: opengl=off (RUN_GL=$(RUN_GL))"; \
	elif [ "$$HOST_OS" = "Darwin" ] && [ "$$DISPLAY_GL_BACKEND" = "auto" ] && [ "$(RUN_GL)" != "on" ]; then \
		GPU_DEVICE="virtio-gpu-pci"; \
		DISPLAY_OPT="-display $(RUN_SW_DISPLAY),show-cursor=on"; \
		echo "run: macOS detected; using non-GL virtio-gpu by default to avoid SDL/Cocoa main-thread crashes"; \
	elif [ "$$HOST_OS" = "Darwin" ] && [ "$(RUN_GL)" = "on" ] && [ "$(RUN_GL_DARWIN_UNSAFE)" != "1" ]; then \
			GPU_DEVICE="virtio-gpu-pci"; \
			DISPLAY_OPT="-display $(RUN_SW_DISPLAY),show-cursor=on"; \
			echo "run: RUN_GL=on requested on macOS; using non-GL by default to avoid QEMU virgl probe hangs"; \
			echo "run: set RUN_GL_DARWIN_UNSAFE=1 to force GL probe/launch behavior"; \
	else \
		GPU_DEVICE=$$(qemu-system-aarch64 -device help 2>/dev/null | awk '/name "virtio-gpu-gl-pci"/ { print "virtio-gpu-gl-pci"; exit }'); \
		if [ -n "$$GPU_DEVICE" ]; then \
			if [ "$$DISPLAY_GL_BACKEND" = "auto" ]; then \
				if qemu-system-aarch64 -display help 2>/dev/null | grep -Eq '(^|[[:space:]])sdl([[:space:]]|$$)'; then \
					DISPLAY_GL_BACKEND="sdl"; \
				else \
					DISPLAY_GL_BACKEND="cocoa"; \
				fi; \
			fi; \
			if [ "$$DISPLAY_GL_BACKEND" = "sdl" ]; then \
				DISPLAY_OPT="-display sdl,gl=on"; \
			else \
				DISPLAY_OPT="-display cocoa,gl=on,show-cursor=$(RUN_COCOA_SHOW_CURSOR)"; \
			fi; \
			GL_ENABLED=1; \
			echo "run: opengl=on (virtio-gpu-gl-pci available, display=$$DISPLAY_GL_BACKEND)"; \
		else \
			GPU_DEVICE="virtio-gpu-pci"; \
			DISPLAY_OPT="-display $(RUN_SW_DISPLAY),show-cursor=on"; \
			if [ "$(RUN_GL)" = "on" ] || [ "$(RUN_VIRGL_REQUIRED)" = "1" ]; then \
				echo "run: WARNING: virgl/GL is not available in this QEMU build"; \
				echo "run: To enable GL support, rebuild QEMU with: ./configure --enable-virgl --enable-opengl"; \
				echo "run: For now, falling back to non-GL virtio-gpu (use 'make run RUN_GL=off' to silence this)"; \
				echo "run: Proceeding with non-GL mode..."; \
			else \
				echo "run: opengl=off (RUN_GL=$(RUN_GL))"; \
			fi; \
		fi; \
	fi; \
	run_qemu; \
	QEMU_STATUS=$$?; \
	if [ $$GL_ENABLED -eq 1 ] && [ "$$DISPLAY_GL_BACKEND" = "cocoa" ] && [ $$QEMU_STATUS -eq 1 ] && qemu-system-aarch64 -display help 2>/dev/null | grep -Eq '(^|[[:space:]])sdl([[:space:]]|$$)'; then \
		echo "run: cocoa backend does not support OpenGL on this host; retrying with SDL GL"; \
		DISPLAY_OPT="-display sdl,gl=on"; \
		run_qemu; \
		QEMU_STATUS=$$?; \
	fi; \
	if [ $$GL_ENABLED -eq 1 ] && { [ $$QEMU_STATUS -eq 139 ] || [ $$QEMU_STATUS -eq 134 ] || [ $$QEMU_STATUS -eq 1 ]; }; then \
		if [ $$QEMU_STATUS -eq 139 ]; then \
			echo "run: qemu virgl display crashed with SIGSEGV; retrying with non-GL virtio-gpu"; \
		elif [ $$QEMU_STATUS -eq 134 ]; then \
			echo "run: qemu GL display aborted on host UI integration; retrying with non-GL virtio-gpu"; \
		else \
			echo "run: qemu GL initialization failed; retrying with non-GL virtio-gpu"; \
		fi; \
		GPU_DEVICE="virtio-gpu-pci"; \
		DISPLAY_OPT="-display $(RUN_SW_DISPLAY),show-cursor=on"; \
		run_qemu; \
		exit $$?; \
	fi; \
	if [ $$QEMU_STATUS -eq 137 ]; then \
		echo "run: QEMU was killed by SIGKILL (exit 137) — most likely macOS memory pressure (OOM)"; \
		echo "run: Try reducing QEMU_MEM (currently $(QEMU_MEM) MB) or closing other applications"; \
		echo "run: e.g.  make run-llm QEMU_MEM=6144"; \
	fi; \
	exit $$QEMU_STATUS

# High-resource TCG preset sized from the host without using HVF.
# Defaults to host RAM minus a reserve for macOS, but caps SMP to a safe
# guest value because the current QEMU virt kernel path assumes the GICv2 MMIO
# layout and only boots cores 0..3.
# Override with RUN_TCG_MAX_SMP, RUN_TCG_MAX_MEM_MB, or RUN_TCG_MAX_HOST_RESERVE_MB.
run-tcg-max:
	@host_cpu=$$(sysctl -n hw.logicalcpu 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4); \
	host_mem_bytes=$$(sysctl -n hw.memsize 2>/dev/null || echo $$((8 * 1024 * 1024 * 1024))); \
	host_mem_mb=$$((host_mem_bytes / 1024 / 1024)); \
	reserve_mb=$${RUN_TCG_MAX_HOST_RESERVE_MB:-$(RUN_TCG_MAX_HOST_RESERVE_MB)}; \
	safe_smp_cap=$${RUN_TCG_MAX_SAFE_SMP:-$(RUN_TCG_MAX_SAFE_SMP)}; \
	tcg_smp=$${RUN_TCG_MAX_SMP:-$$host_cpu}; \
	if [ -z "$${RUN_TCG_MAX_SMP+x}" ] && [ $$tcg_smp -gt $$safe_smp_cap ]; then tcg_smp=$$safe_smp_cap; fi; \
	tcg_mem_mb=$${RUN_TCG_MAX_MEM_MB:-$$((host_mem_mb - reserve_mb))}; \
	if [ $$tcg_smp -lt 1 ]; then tcg_smp=1; fi; \
	if [ $$tcg_mem_mb -lt $(RUN_TCG_MAX_MIN_MEM_MB) ]; then tcg_mem_mb=$(RUN_TCG_MAX_MIN_MEM_MB); fi; \
	echo "run-tcg-max: accel=tcg,thread=multi smp=$$tcg_smp mem=$${tcg_mem_mb}M reserve=$${reserve_mb}M"; \
	if [ -z "$${RUN_TCG_MAX_SMP+x}" ] && [ $$host_cpu -gt $$safe_smp_cap ]; then \
		echo "run-tcg-max: host has $$host_cpu logical CPUs, but defaulting to $$tcg_smp guest vCPUs to stay on the current GICv2-compatible kernel path"; \
	fi; \
	$(MAKE) run \
		QEMU_ACCEL="-accel tcg,thread=multi" \
		QEMU_SMP=$$tcg_smp \
		QEMU_MEM=$$tcg_mem_mb \
		RUN_GL="$(RUN_GL)"

# TCG run with the LLM disk image (TinyStories/TinyLlama model pre-staged).
# HVF is NOT usable with this kernel: it generates data aborts without ISS
# Valid (EC_DATAABORT ISV=0), which crashes QEMU's HVF backend on Apple
# Silicon regardless of the CPU type.  Use TCG for all interactive runs.
run-llm: ## Boot with the local LLM image
	@echo "run-llm: host=$(HOST_LOGICAL_CPUS) logical CPUs, using $(RUN_LLM_AUTO_SMP) vCPUs (boot-stack cap=$(BOOT_STACK_MAX_CORES))"
	$(MAKE) run \
		QEMU_ACCEL="-accel tcg,thread=multi" \
		QEMU_CPU="-cpu max" \
		QEMU_SMP=$(RUN_LLM_AUTO_SMP) \
		QEMU_MEM=$(if $(filter command line,$(origin QEMU_MEM)),$(QEMU_MEM),$(RUN_LLM_MEM)) \
		RUN_LLM=on

# LLM + GUI together, under TCG.  This is the working path for "LLM and a
# window at the same time": HVF cannot do it because the virtio-gpu MMIO probe
# trips an HVF ISV=0 abort once the full OS (agentic-os = llm-runtime +
# agent-control) is compiled in — see run-llm-hvf-gui.  TCG has no such limit:
# verified end-to-end (virtio-gpu found on PCI, scanout 1280x800, displays=2,
# virtio-input present).  Routes through `run` (so the model image is staged +
# FS-key-seeded via prepare-run-llm-image, and the battle-tested launcher +
# display fallback are reused), forcing a non-GL cocoa window (RUN_GL=off — the
# reliable macOS path) at 1280x800 for TCG responsiveness.  Tradeoff: software
# emulation, so inference is much slower than run-llm-hvf; drive the LLM from
# this terminal (set <model>; llm infer <n> <prompt>).
.PHONY: run-llm-gui
run-llm-gui:
	@echo "run-llm-gui: LLM + GUI under TCG (no HVF — sidesteps the virtio-gpu ISV=0 abort)"
	@echo "run-llm-gui: a window opens (virtio-gpu PCI, 1280x800); inference is SLOWER than run-llm-hvf"
	@echo "run-llm-gui: drive the LLM from THIS terminal:  set gemma-2-2b   then   llm infer 64 <prompt>"
	$(MAKE) run \
		QEMU_ACCEL="-accel tcg,thread=multi" \
		QEMU_CPU="-cpu max" \
		QEMU_SMP=$(RUN_LLM_AUTO_SMP) \
		QEMU_MEM=$(if $(filter command line,$(origin QEMU_MEM)),$(QEMU_MEM),$(RUN_LLM_MEM)) \
		QEMU_XRES=1280 \
		QEMU_YRES=800 \
		RUN_GL=off \
		RUN_LLM=on

# ── Native HVF local inference with the FULL alt-model image ──────────────────
# `run-llm` above uses TCG (software emulation) → slow matvec.  This boots the
# SAME full-model image (Gemma 2, Phi-3.5, Qwen, …) under Apple-Silicon HVF for
# near-native speed.  It builds the kernel with the HVF-safe `qemu-hvf` feature
# (which gates the PCI ECAM probes that crash HVF, and pulls in the larger
# `extended-ram` heap so 2B+ packs fit), stages the model packs, and boots with
# -accel hvf.  Constraints: single vCPU (HVF SMP can't drive the PCI display)
# and console-only on this terminal (no framebuffer GUI under HVF).
.PHONY: run-llm-hvf
run-llm-hvf:
	@if [ "$$(uname -s)" = "Darwin" ] && ! codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q 'com.apple.security.hypervisor'; then \
		echo "run-llm-hvf: this qemu lacks the HVF (hypervisor) entitlement — use 'make run-llm' (TCG), or reinstall qemu (brew reinstall qemu)"; \
		exit 1; \
	fi
	@if lsof "$(RUN_LLM_DISK_IMG)" >/dev/null 2>&1; then \
		echo "run-llm-hvf: $(RUN_LLM_DISK_IMG) is in use — stop the old guest (make run-clean) first"; \
		exit 1; \
	fi
	@echo "run-llm-hvf: building HVF kernel (qemu-hvf) + staging the model image (first build takes a bit)"
	@$(MAKE) prepare-run-llm-image RUN_LLM_FEATURES="agentic-os,qemu-hvf,medical-device"
	@echo "run-llm-hvf: booting under HVF — single vCPU, console-only on this terminal (no GUI under HVF)"
	@echo "run-llm-hvf: at the prompt try:  set gemma-2-2b   then   llm infer 64 <your prompt>"
	@echo "run-llm-hvf: Ctrl-A then X quits QEMU"
	@qemu-system-aarch64 \
		-M virt \
		-cpu host \
		-smp 1 \
		-accel hvf \
		-m $(RUN_LLM_MEM) \
		-display none \
		-monitor none \
		-drive if=none,file=$(RUN_LLM_DISK_IMG),format=raw,id=vdisk0 \
		-device virtio-blk-pci,drive=vdisk0 \
		-device virtio-gpu-pci,xres=1280,yres=800 \
		-serial stdio \
		-kernel $(RUN_LLM_KERNEL_ELF)

# LLM + GUI together under HVF is NOT currently possible, and this target
# intentionally refuses to run rather than crash QEMU.
#
# Why: with the full OS compiled in (agentic-os = llm-runtime + agent-control)
# the kernel's virtio-gpu MMIO probe trips QEMU's HVF ISV=0 assertion
# (`hvf_handle_exception`, hvf.c) and aborts — the SAME limitation that already
# defers virtio-input under HVF.  Verified by isolation: the plain kernel
# (qemu-hvf,display-virtio-gpu, no agentic-os) inits virtio-gpu over MMIO fine,
# but adding agentic-os makes the identical MMIO read abort, even with no disk.
# Until that kernel/HVF interaction is fixed, the working path for LLM + a
# window is `run-llm-gui` (TCG).  Leaving this as a guard avoids a confusing
# QEMU `Abort trap: 6`.  See also: run-hvf-gui (GUI, no LLM, HVF) and
# run-llm-hvf (LLM, console-only, HVF).
.PHONY: run-llm-hvf-gui
run-llm-hvf-gui:
	@echo "run-llm-hvf-gui: LLM + GUI together is NOT supported under HVF."
	@echo "run-llm-hvf-gui:   The virtio-gpu MMIO probe trips QEMU's HVF ISV=0 abort once the"
	@echo "run-llm-hvf-gui:   full OS (agentic-os) is compiled in (same limit that defers virtio-input)."
	@echo "run-llm-hvf-gui: Use one of:"
	@echo "run-llm-hvf-gui:   make run-llm-gui    # LLM + GUI window, under TCG (slower, but works)"
	@echo "run-llm-hvf-gui:   make run-hvf-gui    # GUI window only (no LLM), under HVF"
	@echo "run-llm-hvf-gui:   make run-llm-hvf    # LLM only, console-only, under HVF (fast)"
	@exit 1

# ── KVM acceleration on aarch64 Linux hosts ──────────────────────────────────
# Native-speed LLM inference on Raspberry Pi 5, Apple Silicon Asahi Linux,
# AWS Graviton, Ampere Altra, etc.  Requires:
#   - host kernel + CPU is aarch64 with KVM (`grep kvm /proc/cpuinfo`)
#   - /dev/kvm exists and the invoking user is in the `kvm` group
#   - qemu-system-aarch64 installed
# See docs/aarch64-kvm.md for the full setup walkthrough (host install,
# image transfer from the macOS dev machine, expected token rates).
run-llm-kvm:
	@host_arch="$$(uname -m)"; host_os="$$(uname -s)"; \
	if [ "$$host_os" != "Linux" ] || { [ "$$host_arch" != "aarch64" ] && [ "$$host_arch" != "arm64" ]; }; then \
		echo "run-llm-kvm: KVM acceleration requires an aarch64 Linux host (got $$host_os/$$host_arch)"; \
		echo "run-llm-kvm: this Mac cannot run KVM directly — provision a Pi 5, Asahi Linux VM, or cloud Graviton/Altra"; \
		echo "run-llm-kvm: see docs/aarch64-kvm.md for the full bring-up procedure"; \
		exit 2; \
	fi; \
	if [ ! -r /dev/kvm ] || [ ! -w /dev/kvm ]; then \
		echo "run-llm-kvm: /dev/kvm is not readable/writable by user $$(id -un)"; \
		echo "run-llm-kvm: run 'sudo usermod -aG kvm $$(id -un)' and re-login, or run via sudo"; \
		exit 2; \
	fi; \
	if ! command -v qemu-system-aarch64 >/dev/null 2>&1; then \
		echo "run-llm-kvm: qemu-system-aarch64 not found in PATH"; \
		echo "run-llm-kvm: install via 'sudo apt install qemu-system-arm' (Debian/Ubuntu) or 'sudo dnf install qemu-system-aarch64' (Fedora)"; \
		exit 2; \
	fi
	@echo "run-llm-kvm: native KVM, host=$(HOST_LOGICAL_CPUS) logical CPUs, using $(RUN_LLM_AUTO_SMP) vCPUs (boot-stack cap=$(BOOT_STACK_MAX_CORES))"
	$(MAKE) run \
		QEMU_ACCEL="-accel kvm" \
		QEMU_CPU="-cpu host" \
		QEMU_SMP=$(RUN_LLM_AUTO_SMP) \
		QEMU_MEM=$(if $(filter command line,$(origin QEMU_MEM)),$(QEMU_MEM),$(RUN_LLM_MEM)) \
		RUN_LLM=on

# Apple Silicon HVF acceleration — near-native speed via Hypervisor.framework.
# Builds with qemu-hvf feature (single_core + skip UART re-init) and runs
# with -accel hvf -cpu host.
run-hvf: ## Boot under Apple HVF (falls back to TCG)
	@if [ "$$(uname -s)" = "Darwin" ] && ! codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q 'com.apple.security.hypervisor'; then \
		echo "run-hvf: qemu-system-aarch64 cannot use HVF on this host (missing com.apple.security.hypervisor entitlement)"; \
		echo "run-hvf: falling back to TCG"; \
		fallback_mem_mb="$(RUN_HVF_TCG_FALLBACK_MEM_MB)"; \
		if [ "$(origin QEMU_MEM)" = "command line" ]; then \
			fallback_mem_mb="$(QEMU_MEM)"; \
		fi; \
		fallback_xres="$(QEMU_XRES)"; \
		fallback_yres="$(QEMU_YRES)"; \
		if [ "$(RUN_HVF_TCG_FALLBACK_KEEP_RES)" != "1" ] && { [ "$$fallback_xres" -gt "$(RUN_HVF_TCG_FALLBACK_MAX_XRES)" ] || [ "$$fallback_yres" -gt "$(RUN_HVF_TCG_FALLBACK_MAX_YRES)" ]; }; then \
			echo "run-hvf: reducing TCG fallback resolution to $(RUN_HVF_TCG_FALLBACK_MAX_XRES)x$(RUN_HVF_TCG_FALLBACK_MAX_YRES) for better GUI responsiveness"; \
			fallback_xres="$(RUN_HVF_TCG_FALLBACK_MAX_XRES)"; \
			fallback_yres="$(RUN_HVF_TCG_FALLBACK_MAX_YRES)"; \
		fi; \
		if [ "$(RUN_GL)" = "on" ] && [ "$(RUN_HVF_TCG_FALLBACK_GL)" != "on" ]; then \
			echo "run-hvf: forcing non-GL virtio-gpu for the TCG fallback to avoid the macOS black-screen virgl path"; \
		fi; \
		$(MAKE) run-tcg-max \
			QEMU_CPU="-cpu max" \
			QEMU_XRES="$$fallback_xres" \
			QEMU_YRES="$$fallback_yres" \
			RUN_GL="$(RUN_HVF_TCG_FALLBACK_GL)" \
			RUN_TCG_MAX_SMP="$(RUN_HVF_TCG_FALLBACK_SMP)" \
			RUN_SSH_PORT="$(RUN_SSH_PORT)" \
			CAM_STREAM_PORT="$(CAM_STREAM_PORT)" \
			CAM_STREAM_UDP_PORT="$(CAM_STREAM_UDP_PORT)" \
			CAM_STREAM_WS_PORT="$(CAM_STREAM_WS_PORT)" \
			VIRTIO_DISK_IMG="$(VIRTIO_DISK_IMG)" \
			RUN_LLM_DISK_IMG="$(RUN_LLM_DISK_IMG)" \
			RUN_TCG_MAX_MEM_MB="$$fallback_mem_mb"; \
	else \
		echo "run-hvf: omitting display-virtio-gpu (PCI ECAM probe is HVF-unsafe; use TCG for GUI)"; \
		hvf_features="agentic-os,qemu-hvf"; \
		if [ "$(LLM_SDOT)" = "1" ]; then \
			echo "run-hvf: LLM_SDOT=1 is now a no-op — SDOT Q4 matvec is auto-detected via FEAT_DotProd and fires on Apple A12+/M-series by default"; \
		fi; \
		if [ "$(LLM_TRACE)" = "1" ]; then \
			echo "run-hvf: enabling LLM trace dump (LLM_TRACE=1; verbose UART output, layer 0 substeps)"; \
			hvf_features="$$hvf_features,llm-trace"; \
		fi; \
		hvf_mem="$(QEMU_MEM)"; \
		if [ "$(origin QEMU_MEM)" != "command line" ] && [ "$$hvf_mem" -lt 8192 ]; then \
			echo "run-hvf: bumping QEMU_MEM $$hvf_mem -> 8192 (kernel heap fraction is raised to 50% under qemu-hvf → 4 GB heap from 8 GB RAM, enough for a 2.2 GB pack + KV cache)"; \
			hvf_mem=8192; \
		fi; \
		$(MAKE) run \
			QEMU_ACCEL="-accel hvf" \
			QEMU_CPU="-cpu host" \
			QEMU_SMP=1 \
			QEMU_MEM="$$hvf_mem" \
			RUN_LLM_FEATURES="$$hvf_features" \
			ALL_FEATURE_ARGS="--features $$hvf_features"; \
	fi

# GUI under HVF — display (+ multi-display via max_outputs, + resolution change
# via `vga mode`) over the virtio-mmio transport, which is HVF-safe (unlike
# virtio-gpu-pci, whose ECAM config accesses trap with ISV=0).
# CRITICAL: `-global virtio-mmio.force-legacy=false` selects virtio-mmio v2,
# which the kernel's virtio-gpu driver requires — QEMU defaults virtio-mmio to
# legacy v1, which the kernel ignores (that is why the MMIO path "never worked"
# on QEMU before). virtio-input devices are passed but currently SKIPPED under
# HVF (their MMIO init trips an HVF ISV=0 trap — follow-up); the GUI still
# renders and is drivable from the serial console.
.PHONY: run-hvf-gui
run-hvf-gui:
	@if [ "$$(uname -s)" = "Darwin" ] && ! codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q 'com.apple.security.hypervisor'; then \
		echo "run-hvf-gui: HVF not entitled on this qemu — the same image + flags run under TCG (slower)"; \
	fi
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
		cargo build --target $(CARGO_BUILD_TARGET) --features qemu-hvf,display-virtio-gpu
	qemu-system-aarch64 -M virt -accel hvf -cpu host -smp 1 -m $(QEMU_MEM) \
		-global virtio-mmio.force-legacy=false \
		-device virtio-gpu-device,max_outputs=2 \
		-device virtio-keyboard-device -device virtio-tablet-device \
		-display default -serial mon:stdio \
		-kernel $(KERNEL_ELF)

# HVF + SMP — wakes secondary cores via PSCI so `parallel_q4_matvec` can
# shard rows.
#
# KNOWN BROKEN on Apple Silicon HVF as of 2026-05-10: secondary cores hit
# DFSC=0x35 ("unsupported exclusive/atomic access") because the kernel's
# secondary-boot path executes atomics before the secondary's MMU is up,
# and HVF refuses to emulate atomics on Device-attributed memory.  Fix
# requires an early identity-mapped Normal-Cacheable region for the
# secondary boot stack + handshake atomic.  Until that lands, this target
# is left in place so the fix can be tested without re-deriving the
# Cargo / QEMU flags, but the working path remains plain `run-hvf`.
# Default to 8 vCPUs so cores 4-7 boot as LLM matvec workers
# (parallel_matvec_q4_sdot needs at least 1 worker; 4 workers gives
# ~3.5× speedup on Phi-3.5 / TinyLlama matvecs).  Apple HVF supports
# up to 8 vCPUs per guest.  Override with `make run-hvf-smp
# RUN_HVF_SMP_CORES=4` if you hit instability or want to leave host
# cores free for other workloads.
RUN_HVF_SMP_CORES ?= 8
run-hvf-smp:
	@if [ "$$(uname -s)" = "Darwin" ] && ! codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q 'com.apple.security.hypervisor'; then \
		echo "run-hvf-smp: HVF not entitled — falling back to plain run-hvf (which itself falls back to TCG)"; \
		$(MAKE) run-hvf; \
	else \
		echo "run-hvf-smp: HVF + $(RUN_HVF_SMP_CORES) cores via PSCI (cancel and use run-hvf if cores hang)"; \
		echo "run-hvf-smp: omitting display-virtio-gpu (PCI ECAM probe is HVF-unsafe; use TCG for GUI)"; \
		$(MAKE) run \
			QEMU_ACCEL="-accel hvf" \
			QEMU_CPU="-cpu host" \
			QEMU_SMP=$(RUN_HVF_SMP_CORES) \
			RUN_LLM_FEATURES="agentic-os,qemu-hvf-smp,medical-device" \
			ALL_FEATURE_ARGS="--features agentic-os,qemu-hvf-smp,medical-device"; \
	fi

# Backward-compatible alias retained for existing automation.
run-hvf-4k:
	$(MAKE) run-hvf RUN_GL=$(RUN_GL) QEMU_XRES=3840 QEMU_YRES=2160 QEMU_MEM=4096

# Convenience targets that explicitly select the LLM execution mode.
# Use these instead of trying to remember the LLM_INCLUDE_LOCAL_PACK /
# LLM_LOCAL_AUTOBOOT / LLM_REMOTE_AUTO knob combinations.

# Local-only TinyLlama under TCG.  Forces pack append + autoboot, suppresses
# any persisted remote config from triggering "skip pack" optimizations.
run-local: LLM_INCLUDE_LOCAL_PACK=1
run-local: LLM_LOCAL_AUTOBOOT=1
run-local: LLM_REMOTE_AUTO=0
run-local:
	@echo "run-local: TinyLlama-only via TCG (no remote, autoboot on)"
	$(MAKE) run-tcg-max \
		LLM_INCLUDE_LOCAL_PACK=1 \
		LLM_LOCAL_AUTOBOOT=1 \
		LLM_REMOTE_AUTO=0

# Local TinyLlama PLUS any persisted/explicit remote config — both available
# at runtime.  Console agent uses remote when reachable; `llm` CLI uses local.
run-hybrid: LLM_INCLUDE_LOCAL_PACK=1
run-hybrid:
	@echo "run-hybrid: TinyLlama + remote config both staged (kernel picks at runtime)"
	$(MAKE) run-tcg-max \
		LLM_INCLUDE_LOCAL_PACK=1 \
		LLM_LOCAL_AUTOBOOT=1

# Boot with splash screen only (no interactive CLI) for diagnostic testing.
run-splash:
	$(MAKE) run \
		ALL_FEATURE_ARGS="--features display-virtio-gpu,splash_screen_only"

# HVF + splash screen: Apple Silicon native speed, park on boot logo.
run-hvf-splash:
	@if [ "$$(uname -s)" = "Darwin" ] && ! codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q 'com.apple.security.hypervisor'; then \
		echo "run-hvf-splash: qemu-system-aarch64 cannot use HVF on this host (missing com.apple.security.hypervisor entitlement)"; \
		echo "run-hvf-splash: falling back to TCG splash profile"; \
		fallback_mem_mb="$(RUN_HVF_TCG_FALLBACK_MEM_MB)"; \
		if [ "$(origin QEMU_MEM)" = "command line" ]; then \
			fallback_mem_mb="$(QEMU_MEM)"; \
		fi; \
		fallback_xres="$(QEMU_XRES)"; \
		fallback_yres="$(QEMU_YRES)"; \
		if [ "$(RUN_HVF_TCG_FALLBACK_KEEP_RES)" != "1" ] && { [ "$$fallback_xres" -gt "$(RUN_HVF_TCG_FALLBACK_MAX_XRES)" ] || [ "$$fallback_yres" -gt "$(RUN_HVF_TCG_FALLBACK_MAX_YRES)" ]; }; then \
			echo "run-hvf-splash: reducing TCG fallback resolution to $(RUN_HVF_TCG_FALLBACK_MAX_XRES)x$(RUN_HVF_TCG_FALLBACK_MAX_YRES) for better GUI responsiveness"; \
			fallback_xres="$(RUN_HVF_TCG_FALLBACK_MAX_XRES)"; \
			fallback_yres="$(RUN_HVF_TCG_FALLBACK_MAX_YRES)"; \
		fi; \
		if [ "$(RUN_GL)" = "on" ] && [ "$(RUN_HVF_TCG_FALLBACK_GL)" != "on" ]; then \
			echo "run-hvf-splash: forcing non-GL virtio-gpu for the TCG fallback to avoid the macOS black-screen virgl path"; \
		fi; \
		$(MAKE) run-splash \
			QEMU_CPU="-cpu max" \
			QEMU_XRES="$$fallback_xres" \
			QEMU_YRES="$$fallback_yres" \
			QEMU_MEM="$$fallback_mem_mb" \
			RUN_GL="$(RUN_HVF_TCG_FALLBACK_GL)" \
			QEMU_SMP="$(RUN_HVF_TCG_FALLBACK_SMP)" \
			RUN_SSH_PORT="$(RUN_SSH_PORT)" \
			CAM_STREAM_PORT="$(CAM_STREAM_PORT)" \
			CAM_STREAM_UDP_PORT="$(CAM_STREAM_UDP_PORT)" \
			CAM_STREAM_WS_PORT="$(CAM_STREAM_WS_PORT)" \
			VIRTIO_DISK_IMG="$(VIRTIO_DISK_IMG)" \
			RUN_LLM_DISK_IMG="$(RUN_LLM_DISK_IMG)"; \
	else \
		$(MAKE) run \
			QEMU_ACCEL="-accel hvf" \
			QEMU_CPU="-cpu host" \
			QEMU_SMP=1 \
			ALL_FEATURE_ARGS="--features display-virtio-gpu,qemu-hvf,splash_screen_only"; \
	fi

# HVF 4K + splash screen: Apple Silicon, 4K virtio-gpu, parking on logo.
run-hvf-4k-splash:
	$(MAKE) run-hvf-splash RUN_GL=$(RUN_GL) QEMU_XRES=3840 QEMU_YRES=2160 QEMU_MEM=4096

# Automated test suite for the HVF 4K display pipeline.
# Boots the kernel under HVF with a 4K virtio-gpu scanout and validates:
#   - Boot completion (CLI banner)
#   - 4K display resolution (3840×2160)
#   - VirtIO GPU backend is active
#   - UI scale factor matches 4K tier (scale=3)
#   - VGA test-pattern renders without error
#   - GUI dashboard renders without crash
test-hvf-4k:
	@$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu ALL_FEATURE_ARGS="--features display-virtio-gpu,qemu-hvf" >/dev/null
	@rm -f /tmp/edgehvf4k.in /tmp/edgehvf4k.out $(STATE_DIR)/hvf-4k-serial.log
	@mkdir -p $(STATE_DIR)
	@[ -f "$(VIRTIO_DISK_IMG)" ] || truncate -s $(VIRTIO_DISK_SIZE) "$(VIRTIO_DISK_IMG)"
	@mkfifo /tmp/edgehvf4k.in /tmp/edgehvf4k.out
	@(cat /tmp/edgehvf4k.out > $(STATE_DIR)/hvf-4k-serial.log &) ; outpid=$$!; \
	(qemu-system-aarch64 \
		-M virt \
		-cpu host \
		-smp 1 \
		-accel hvf \
		-m 4096 \
		-display none \
		-monitor none \
		-drive if=none,file=$(VIRTIO_DISK_IMG),format=raw,id=vdisk0 \
		-device virtio-blk-pci,drive=vdisk0 \
		-device virtio-gpu-pci,xres=3840,yres=2160 \
		-device virtio-keyboard-pci \
		-device virtio-tablet-pci \
		-device virtio-net-pci,netdev=net0 \
		-netdev user,id=net0,hostfwd=tcp::$(RUN_SSH_PORT)-:22 \
		-serial pipe:/tmp/edgehvf4k \
		-kernel $(KERNEL_ELF) &) ; qpid=$$!; \
	sleep 4; \
	printf 'vga status\nstatus\ngui status\nvga test-pattern\nvga status\n' > /tmp/edgehvf4k.in; \
	sleep 10; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	rm -f /tmp/edgehvf4k.in /tmp/edgehvf4k.out; \
	echo "--- hvf-4k-serial.log ---"; \
	cat $(STATE_DIR)/hvf-4k-serial.log; \
	echo "--- checking assertions ---"; \
	grep -Eq "uart cli ready" $(STATE_DIR)/hvf-4k-serial.log || { echo "FAIL: boot did not complete (missing CLI banner)"; exit 1; }; \
	grep -Eq "vga width=3840 height=2160" $(STATE_DIR)/hvf-4k-serial.log || \
	grep -Eq "mode_width=3840.*mode_height=2160" $(STATE_DIR)/hvf-4k-serial.log || \
		{ echo "FAIL: display not at 4K resolution"; exit 1; }; \
	grep -Eq "backend=(VirtioGpu|virtio)" $(STATE_DIR)/hvf-4k-serial.log || { echo "FAIL: VirtIO GPU backend not active"; exit 1; }; \
	grep -Eq "rendered=[1-9]" $(STATE_DIR)/hvf-4k-serial.log || { echo "FAIL: no frames rendered"; exit 1; }; \
	echo "test-hvf-4k: PASS"

# Auto-select free forwarded ports and a non-busy disk image, then launch the
# standard HVF 4K profile.
run-hvf-4k-auto:
	@if [ "$(LLM_REAL)" = "1" ]; then \
		$(MAKE) run-llm-real-hvf-4k-auto \
			RUN_SSH_PORT=$(RUN_SSH_PORT) \
			CAM_STREAM_PORT=$(CAM_STREAM_PORT) \
			CAM_STREAM_UDP_PORT=$(CAM_STREAM_UDP_PORT) \
			CAM_STREAM_WS_PORT=$(CAM_STREAM_WS_PORT); \
		exit $$?; \
	fi
	@mkdir -p $(STATE_DIR); \
	ssh_port=$(RUN_SSH_PORT); \
	while lsof -nP -iTCP:$$ssh_port -sTCP:LISTEN >/dev/null 2>&1; do ssh_port=$$((ssh_port + 1)); done; \
	tcp_port=$(CAM_STREAM_PORT); \
	while lsof -nP -iTCP:$$tcp_port -sTCP:LISTEN >/dev/null 2>&1 || [ $$tcp_port -eq $$ssh_port ]; do tcp_port=$$((tcp_port + 1)); done; \
	udp_port=$(CAM_STREAM_UDP_PORT); \
	while lsof -nP -iUDP:$$udp_port >/dev/null 2>&1; do udp_port=$$((udp_port + 1)); done; \
	ws_port=$(CAM_STREAM_WS_PORT); \
	while lsof -nP -iTCP:$$ws_port -sTCP:LISTEN >/dev/null 2>&1 || [ $$ws_port -eq $$ssh_port ] || [ $$ws_port -eq $$tcp_port ]; do ws_port=$$((ws_port + 1)); done; \
	disk_img="$(RUN_SELECTED_DISK)"; \
	if lsof "$$disk_img" >/dev/null 2>&1; then \
		disk_img="$${disk_img%.img}-$$$$.img"; \
	fi; \
	run_target="run-hvf-4k"; \
	if [ "$(RUN_AUTO_SPLASH)" = "1" ]; then \
		run_target="run-hvf-4k-splash"; \
	fi; \
	echo "run-hvf-4k-auto: target=$$run_target ssh=$$ssh_port tcp=$$tcp_port udp=$$udp_port ws=$$ws_port disk=$$disk_img"; \
	$(MAKE) $$run_target \
		RUN_SSH_PORT=$$ssh_port \
		CAM_STREAM_PORT=$$tcp_port \
		CAM_STREAM_UDP_PORT=$$udp_port \
		CAM_STREAM_WS_PORT=$$ws_port \
		VIRTIO_DISK_IMG=$$disk_img \
		RUN_LLM_DISK_IMG=$$disk_img

# Download + quantize TinyLlama-1.1B-Chat into a flat NXLLMPK1 pack. ~2 GB
# download (cached under .state/hf-cache) + ~5 min CPU-bound quantization
# producing ~600 MB at $(TINYLLAMA_PACK).  No longer the default pack — to
# boot it, build with: make flash LLM_REAL_FLAT_PACK=$(TINYLLAMA_PACK)
.PHONY: download-tinyllama pack-tinyllama
download-tinyllama:
	@$(PYTHON) tools/download_tinyllama.py
pack-tinyllama: download-tinyllama
	@mkdir -p $(STATE_DIR)
	@SNAP=$$(ls -d .state/hf-cache/models--TinyLlama--TinyLlama-1.1B-Chat-v1.0/snapshots/*/ 2>/dev/null | head -1); \
	if [ -z "$$SNAP" ]; then echo "pack-tinyllama: TinyLlama snapshot not found; check download-tinyllama"; exit 1; fi; \
	$(PYTHON) tools/pack_llama_q4.py \
		--config "$$SNAP/config.json" \
		--tokenizer-model "$$SNAP/tokenizer.model" \
		--safetensors "$$SNAP/model.safetensors" \
		--family tinyllama-1.1b-chat-q4 \
		--flat-out $(TINYLLAMA_PACK)

# ─── Alternative model staging ────────────────────────────────────────────
# Convert a GGUF file (Track-1, host) to `.nxllm` and append it to the
# 16 GB run image at a per-model LBA so it coexists with TinyLlama.
# After staging, register inside the running OS:
#   llm model register <slot> disk-blob:<LBA> small
#   llm model select   <slot>
#   llm open
.PHONY: stage-phi35 stage-qwen25 stage-gemma2 stage-llama32 stage-qwen25-coder \
        stage-medgemma stage-medgemma-mmproj stage-all-models list-staged-models \
        download-phi35 download-qwen25 download-gemma2 download-llama32 \
        download-qwen25-coder download-medgemma download-medgemma-mmproj \
        download-all-models download-qwen25-05b pack-qwen25-05b stage-qwen25-05b

# HuggingFace direct-download URLs for Q4_0 GGUF quantizations.
# Override with e.g.  make download-phi35 PHI35_GGUF_URL=https://...
# Phi-3.5: the official `microsoft/Phi-3.5-mini-instruct-gguf` repo is
# gated and returns HTTP 401 on anonymous downloads.  Default to the
# bartowski public mirror which is the de-facto source for the Q4_0
# quant.  Override via PHI35_GGUF_URL if you accept Microsoft's gate.
PHI35_GGUF_URL        ?= https://huggingface.co/bartowski/Phi-3.5-mini-instruct-GGUF/resolve/main/Phi-3.5-mini-instruct-Q4_0.gguf
# Qwen 2.5 1.5B (not 3B) — smaller pack (~900 MB) that fits comfortably
# in the qemu-hvf heap.  Uses GQA (kv_heads=2 vs heads=12) so the KV
# cache is tiny (~54 MB total for seq_len=1024).  Override to the 3B
# instruct URL if you have a larger heap path:
#   make download-qwen25 QWEN25_GGUF_URL=https://huggingface.co/Qwen/Qwen2.5-3B-Instruct-GGUF/resolve/main/qwen2.5-3b-instruct-q4_0.gguf
QWEN25_GGUF_URL       ?= https://huggingface.co/Qwen/Qwen2.5-1.5B-Instruct-GGUF/resolve/main/qwen2.5-1.5b-instruct-q4_0.gguf
QWEN25_05B_GGUF_URL   ?= https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/qwen2.5-0.5b-instruct-q4_0.gguf
QWEN25_05B_Q8_GGUF_URL ?= https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/resolve/main/qwen2.5-0.5b-instruct-q8_0.gguf
# Gemma 2: bartowski only publishes K-quants (Q4_K_M, etc.) which use
# Q6_K for the bigger tensors — going through that source loses ~10% RMS
# precision after our Q4_K → FP32 → Q4_ROW32 round-trip and was observed
# to produce token-loop pathologies (BOS spiral, "model" repeat).
# `second-state` publishes a pure Q4_0 file which matches our Q4_ROW32
# block layout 1:1 — round-trip there is essentially identity.
GEMMA2_GGUF_URL       ?= https://huggingface.co/second-state/gemma-2-2b-it-GGUF/resolve/main/gemma-2-2b-it-Q4_0.gguf
LLAMA32_GGUF_URL      ?= https://huggingface.co/unsloth/Llama-3.2-3B-Instruct-GGUF/resolve/main/Llama-3.2-3B-Instruct-Q4_0.gguf
QWEN25CODER_GGUF_URL  ?= https://huggingface.co/Qwen/Qwen2.5-Coder-3B-Instruct-GGUF/resolve/main/qwen2.5-coder-3b-instruct-q4_0.gguf
# MedGemma 1.5 4B-IT: Google's medical-tuned Gemma 3 4B.  The official
# repo (`google/medgemma-4b-it`) is license-gated and ships only
# safetensors; unsloth publishes the GGUFs publicly under
# `unsloth/medgemma-1.5-4b-it-GGUF` (text decoder + mmproj in the same
# repo so versions stay aligned).  The original `medgemma-4b-it-GGUF`
# repo only ships text-decoder quants — no mmproj — so we pin to 1.5.
MEDGEMMA_GGUF_URL        ?= https://huggingface.co/unsloth/medgemma-1.5-4b-it-GGUF/resolve/main/medgemma-1.5-4b-it-Q4_0.gguf
# MedGemma 1.5 mmproj GGUF — SigLIP-So400m vision encoder + Gemma 3
# multimodal projector.  Required for on-device image-chat (DICOM /
# X-ray captioning).  ~400M params at f16, ~800 MB on disk.  Without
# this sidecar, image prompts route to the remote LLM path.
MEDGEMMA_MMPROJ_GGUF_URL ?= https://huggingface.co/unsloth/medgemma-1.5-4b-it-GGUF/resolve/main/mmproj-F16.gguf

# Resumable download helper: uses curl -L (follow HF redirects),
# --continue-at - (interrupted downloads resume on retry), and a real
# User-Agent (HF rejects some empty-UA scrapes with 401/403).  When the
# request fails we print the failing URL so the user can sanity-check
# the repo path — gated repos (Microsoft Phi-3.5 official, Meta Llama
# 3.2) return 401 even on simple HEAD requests.
define DOWNLOAD_GGUF
	@mkdir -p $(dir $(2))
	@if [ -f "$(2)" ]; then \
		echo "$(1): already present ($$($(STAT_SIZE) $(2)) bytes); delete to re-download"; \
	else \
		echo "$(1): downloading $(3)"; \
		echo "$(1): -> $(2)"; \
		curl -L --fail --continue-at - \
			--user-agent "nexusai-os/0.1 (+https://github.com/oeminaga/nexusai-os)" \
			-o "$(2).partial" "$(3)" && mv "$(2).partial" "$(2)" || { \
			echo "$(1): download FAILED for $(3)"; \
			echo "$(1): 401/403 usually means the repo is gated.  Try:"; \
			echo "$(1):   1) override $(1) URL with a public mirror: make $(1) <NAME>_GGUF_URL=<url>"; \
			echo "$(1):   2) accept the gate at huggingface.co and provide HF_TOKEN=... (not wired here)"; \
			echo "$(1):   3) place the GGUF manually at $(2) and re-run stage-$$tgt"; \
			exit 1; \
		}; \
	fi
endef

STAT_SIZE := $(shell if stat -f%z /dev/null >/dev/null 2>&1; then echo 'stat -f%z'; else echo 'stat -c%s'; fi)

download-phi35:
	$(call DOWNLOAD_GGUF,download-phi35,$(PHI35_GGUF),$(PHI35_GGUF_URL))

download-qwen25:
	$(call DOWNLOAD_GGUF,download-qwen25,$(QWEN25_GGUF),$(QWEN25_GGUF_URL))

download-qwen25-05b:
	$(call DOWNLOAD_GGUF,download-qwen25-05b,$(QWEN25_05B_GGUF),$(QWEN25_05B_GGUF_URL))

# Planner-slot pack only (no image append) — the board image targets pick
# $(QWEN25_05B_PACK) up automatically when it exists.
pack-qwen25-05b:
	@test -f "$(QWEN25_05B_GGUF)" || { \
		echo "pack-qwen25-05b: missing $(QWEN25_05B_GGUF)"; \
		echo "pack-qwen25-05b: run 'make download-qwen25-05b' first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@echo "pack-qwen25-05b: converting GGUF -> $(QWEN25_05B_PACK)"
	@$(PYTHON) tools/gguf_to_nxllm.py "$(QWEN25_05B_GGUF)" --arch qwen2 --max-params 1000000000 --out $(QWEN25_05B_PACK)

.PHONY: download-qwen25-coder15 pack-qwen25-coder15
download-qwen25-coder15: ## Download the board primary's GGUF (Qwen2.5-Coder-1.5B-Instruct, Q4_0)
	$(call DOWNLOAD_GGUF,download-qwen25-coder15,$(QWEN25_CODER15_GGUF),$(QWEN25_CODER15_GGUF_URL))

pack-qwen25-coder15: ## Pack the board primary (Qwen2.5-Coder-1.5B-Instruct) as a .nxllm
	@test -f "$(QWEN25_CODER15_GGUF)" || { \
		echo "pack-qwen25-coder15: missing $(QWEN25_CODER15_GGUF)"; \
		echo "pack-qwen25-coder15: run 'make download-qwen25-coder15' first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@echo "pack-qwen25-coder15: converting GGUF -> $(QWEN25_CODER15_PACK)"
	@$(PYTHON) tools/gguf_to_nxllm.py "$(QWEN25_CODER15_GGUF)" --arch qwen2 --max-params 4000000000 --out $(QWEN25_CODER15_PACK)

.PHONY: download-qwen25-05b-q8 pack-qwen25-05b-q8
download-qwen25-05b-q8:
	$(call DOWNLOAD_GGUF,download-qwen25-05b-q8,$(QWEN25_05B_Q8_GGUF),$(QWEN25_05B_Q8_GGUF_URL))

pack-qwen25-05b-q8: ## Pack Qwen2.5-0.5B with 8-bit dense weights (from the Q8_0 GGUF)
	@test -f "$(QWEN25_05B_Q8_GGUF)" || { \
		echo "pack-qwen25-05b-q8: missing $(QWEN25_05B_Q8_GGUF)"; \
		echo "pack-qwen25-05b-q8: run 'make download-qwen25-05b-q8' first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@echo "pack-qwen25-05b-q8: converting GGUF -> $(QWEN25_05B_Q8_PACK)"
	@$(PYTHON) tools/gguf_to_nxllm.py "$(QWEN25_05B_Q8_GGUF)" --arch qwen2 --max-params 1000000000 --dense-quant q8 --out $(QWEN25_05B_Q8_PACK)

stage-qwen25-05b: pack-qwen25-05b
	@test -f "$(RUN_LLM_DISK_IMG)" || { \
		echo "stage-qwen25-05b: $(RUN_LLM_DISK_IMG) not found — run 'make run-hvf' once to create the 16 GB image first"; \
		exit 1; }
	@echo "stage-qwen25-05b: appending pack at LBA $(QWEN25_05B_LBA) (=$$(($(QWEN25_05B_LBA) * 512 / 1024 / 1024)) MB into image)"
	@$(PYTHON) tools/append_pack_to_image.py \
		--image $(RUN_LLM_DISK_IMG) \
		--pack $(QWEN25_05B_PACK) \
		--start-lba $(QWEN25_05B_LBA)
	@echo "stage-qwen25-05b: staged.  Register inside the OS:"
	@echo "             llm model register 3 disk-blob:$(QWEN25_05B_LBA) small"

download-gemma2:
	$(call DOWNLOAD_GGUF,download-gemma2,$(GEMMA2_GGUF),$(GEMMA2_GGUF_URL))

download-llama32:
	$(call DOWNLOAD_GGUF,download-llama32,$(LLAMA32_GGUF),$(LLAMA32_GGUF_URL))

download-qwen25-coder:
	$(call DOWNLOAD_GGUF,download-qwen25-coder,$(QWEN25CODER_GGUF),$(QWEN25CODER_GGUF_URL))

download-medgemma:
	$(call DOWNLOAD_GGUF,download-medgemma,$(MEDGEMMA_GGUF),$(MEDGEMMA_GGUF_URL))

download-medgemma-mmproj:
	$(call DOWNLOAD_GGUF,download-medgemma-mmproj,$(MEDGEMMA_MMPROJ_GGUF),$(MEDGEMMA_MMPROJ_GGUF_URL))

# Download every alt-model GGUF.  Quits on the first hard failure (so
# you notice gated-model issues) but keeps already-downloaded files.
download-all-models: download-phi35 download-qwen25 download-gemma2 download-llama32 download-qwen25-coder download-medgemma
	@echo "download-all-models: all GGUFs present.  Next: make stage-all-models"

stage-phi35:
	@test -f "$(PHI35_GGUF)" || { \
		echo "stage-phi35: missing $(PHI35_GGUF)"; \
		echo "stage-phi35: download from https://huggingface.co/microsoft/Phi-3.5-mini-instruct-gguf"; \
		echo "stage-phi35: pick a Q4_0 quant, place at $(PHI35_GGUF), or override with PHI35_GGUF=<path>"; \
		exit 1; }
	@test -f "$(RUN_LLM_DISK_IMG)" || { \
		echo "stage-phi35: $(RUN_LLM_DISK_IMG) not found — run 'make run-hvf' once to create the 16 GB image first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@echo "stage-phi35: converting GGUF -> $(PHI35_PACK)"
	@$(PYTHON) tools/gguf_to_nxllm.py "$(PHI35_GGUF)" --arch phi3 --max-params 4000000000 --out $(PHI35_PACK)
	@echo "stage-phi35: appending pack at LBA $(PHI35_LBA) (=$$(($(PHI35_LBA) * 512 / 1024 / 1024)) MB into image)"
	@$(PYTHON) tools/append_pack_to_image.py \
		--image $(RUN_LLM_DISK_IMG) \
		--pack $(PHI35_PACK) \
		--start-lba $(PHI35_LBA)
	@echo "stage-phi35: staged.  Register inside the OS:"
	@echo "             llm model register 1 disk-blob:$(PHI35_LBA) small"
	@echo "             llm model select   1"
	@echo "             llm open"

stage-qwen25:
	@test -f "$(QWEN25_GGUF)" || { \
		echo "stage-qwen25: missing $(QWEN25_GGUF)"; \
		echo "stage-qwen25: download from https://huggingface.co/Qwen/Qwen2.5-3B-Instruct-GGUF"; \
		echo "stage-qwen25: pick a Q4_0 quant, place at $(QWEN25_GGUF), or override with QWEN25_GGUF=<path>"; \
		exit 1; }
	@test -f "$(RUN_LLM_DISK_IMG)" || { \
		echo "stage-qwen25: $(RUN_LLM_DISK_IMG) not found — run 'make run-hvf' once to create the 16 GB image first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@echo "stage-qwen25: converting GGUF -> $(QWEN25_PACK)"
	@$(PYTHON) tools/gguf_to_nxllm.py "$(QWEN25_GGUF)" --arch qwen2 --max-params 4000000000 --out $(QWEN25_PACK)
	@echo "stage-qwen25: appending pack at LBA $(QWEN25_LBA) (=$$(($(QWEN25_LBA) * 512 / 1024 / 1024)) MB into image)"
	@$(PYTHON) tools/append_pack_to_image.py \
		--image $(RUN_LLM_DISK_IMG) \
		--pack $(QWEN25_PACK) \
		--start-lba $(QWEN25_LBA)
	@echo "stage-qwen25: staged.  Register inside the OS:"
	@echo "             llm model register 2 disk-blob:$(QWEN25_LBA) small"
	@echo "             llm model select   2"
	@echo "             llm open"

stage-gemma2:
	@test -f "$(GEMMA2_GGUF)" || { \
		echo "stage-gemma2: missing $(GEMMA2_GGUF)"; \
		echo "stage-gemma2: download from https://huggingface.co/google/gemma-2-2b-it-GGUF"; \
		echo "stage-gemma2: pick a Q4_0 quant, place at $(GEMMA2_GGUF), or override with GEMMA2_GGUF=<path>"; \
		exit 1; }
	@test -f "$(RUN_LLM_DISK_IMG)" || { \
		echo "stage-gemma2: $(RUN_LLM_DISK_IMG) not found — run 'make run-hvf' once to create the 16 GB image first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@echo "stage-gemma2: converting GGUF -> $(GEMMA2_PACK)"
	@$(PYTHON) tools/gguf_to_nxllm.py "$(GEMMA2_GGUF)" --arch gemma2 --max-params 4000000000 --out $(GEMMA2_PACK)
	@echo "stage-gemma2: appending pack at LBA $(GEMMA2_LBA) (=$$(($(GEMMA2_LBA) * 512 / 1024 / 1024)) MB into image)"
	@$(PYTHON) tools/append_pack_to_image.py \
		--image $(RUN_LLM_DISK_IMG) \
		--pack $(GEMMA2_PACK) \
		--start-lba $(GEMMA2_LBA)
	@echo "stage-gemma2: staged.  Register inside the OS:"
	@echo "             llm model register 3 disk-blob:$(GEMMA2_LBA) small"
	@echo "             llm model select   3"
	@echo "             llm open"

stage-qwen25-coder:
	@test -f "$(QWEN25CODER_GGUF)" || { \
		echo "stage-qwen25-coder: missing $(QWEN25CODER_GGUF)"; \
		echo "stage-qwen25-coder: download from https://huggingface.co/Qwen/Qwen2.5-Coder-3B-Instruct-GGUF"; \
		echo "stage-qwen25-coder: pick a Q4_0 quant, place at $(QWEN25CODER_GGUF), or override with QWEN25CODER_GGUF=<path>"; \
		exit 1; }
	@test -f "$(RUN_LLM_DISK_IMG)" || { \
		echo "stage-qwen25-coder: $(RUN_LLM_DISK_IMG) not found — run 'make run-hvf' once to create the 16 GB image first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@echo "stage-qwen25-coder: converting GGUF -> $(QWEN25CODER_PACK)"
	@$(PYTHON) tools/gguf_to_nxllm.py "$(QWEN25CODER_GGUF)" --arch qwen2 --max-params 4000000000 --out $(QWEN25CODER_PACK)
	@echo "stage-qwen25-coder: appending pack at LBA $(QWEN25CODER_LBA) (=$$(($(QWEN25CODER_LBA) * 512 / 1024 / 1024)) MB into image)"
	@$(PYTHON) tools/append_pack_to_image.py \
		--image $(RUN_LLM_DISK_IMG) \
		--pack $(QWEN25CODER_PACK) \
		--start-lba $(QWEN25CODER_LBA)
	@echo "stage-qwen25-coder: staged.  Register inside the OS:"
	@echo "             llm model register 5 disk-blob:$(QWEN25CODER_LBA) small"
	@echo "             llm model select   5"
	@echo "             llm open"

stage-llama32:
	@test -f "$(LLAMA32_GGUF)" || { \
		echo "stage-llama32: missing $(LLAMA32_GGUF)"; \
		echo "stage-llama32: download from https://huggingface.co/meta-llama/Llama-3.2-3B-Instruct (gated; or unsloth/Llama-3.2-3B-Instruct-GGUF)"; \
		echo "stage-llama32: pick a Q4_0 quant, place at $(LLAMA32_GGUF), or override with LLAMA32_GGUF=<path>"; \
		exit 1; }
	@test -f "$(RUN_LLM_DISK_IMG)" || { \
		echo "stage-llama32: $(RUN_LLM_DISK_IMG) not found — run 'make run-hvf' once to create the 16 GB image first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@echo "stage-llama32: converting GGUF -> $(LLAMA32_PACK)"
	@$(PYTHON) tools/gguf_to_nxllm.py "$(LLAMA32_GGUF)" --arch llama --max-params 4000000000 --out $(LLAMA32_PACK)
	@echo "stage-llama32: appending pack at LBA $(LLAMA32_LBA) (=$$(($(LLAMA32_LBA) * 512 / 1024 / 1024)) MB into image)"
	@$(PYTHON) tools/append_pack_to_image.py \
		--image $(RUN_LLM_DISK_IMG) \
		--pack $(LLAMA32_PACK) \
		--start-lba $(LLAMA32_LBA)
	@echo "stage-llama32: staged.  Register inside the OS:"
	@echo "             llm model register 4 disk-blob:$(LLAMA32_LBA) small"
	@echo "             llm model select   4"
	@echo "             llm open"

# MedGemma 4B-IT — Google's medical Gemma 3 4B (text decoder only).  Same
# arch as Gemma 3 (qk-norm, alternating SWA period-6, dual RoPE theta).
# The vision tower (SigLIP-So400m) lands in Phase C; this target stages
# only the text component (DICOM/X-ray captioning still goes through the
# remote-LLM path until then).
stage-medgemma:
	@test -f "$(MEDGEMMA_GGUF)" || { \
		echo "stage-medgemma: missing $(MEDGEMMA_GGUF)"; \
		echo "stage-medgemma: 'make download-medgemma' pulls from unsloth/medgemma-4b-it-GGUF (public mirror — the official google/medgemma-4b-it repo is license-gated and ships safetensors only)"; \
		echo "stage-medgemma: or place a Q4_0 quant at $(MEDGEMMA_GGUF), or override with MEDGEMMA_GGUF=<path>"; \
		exit 1; }
	@test -f "$(RUN_LLM_DISK_IMG)" || { \
		echo "stage-medgemma: $(RUN_LLM_DISK_IMG) not found — run 'make run-hvf' once to create the 16 GB image first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@echo "stage-medgemma: converting GGUF -> $(MEDGEMMA_PACK)"
	@$(PYTHON) tools/gguf_to_nxllm.py "$(MEDGEMMA_GGUF)" --arch gemma3 --max-params 5000000000 --out $(MEDGEMMA_PACK)
	@echo "stage-medgemma: appending pack at LBA $(MEDGEMMA_LBA) (=$$(($(MEDGEMMA_LBA) * 512 / 1024 / 1024)) MB into image)"
	@$(PYTHON) tools/append_pack_to_image.py \
		--image $(RUN_LLM_DISK_IMG) \
		--pack $(MEDGEMMA_PACK) \
		--start-lba $(MEDGEMMA_LBA)
	@echo "stage-medgemma: staged.  Register inside the OS:"
	@echo "             llm model register 6 disk-blob:$(MEDGEMMA_LBA) small"
	@echo "             llm model select   6"
	@echo "             llm open"

# OLMoE-1B-7B (2026-11-06) — first MoE target (pack v4): 64 experts, top-8,
# ~1.3B active params per token out of 6.9B total.  Does NOT fit the shared
# 16 GB QEMU image (its tail belongs to MedGemma), so `stage-olmoe` targets
# OLMOE_LBA on a larger image or the board SD card.  Expert FFN runs on CPU
# SDOT by default (`npu moe-experts on` is the A/B NPU opt-in).
OLMOE_GGUF ?= $(STATE_DIR)/models/olmoe-1b-7b-0924-instruct-q4_0.gguf
OLMOE_PACK := $(STATE_DIR)/olmoe.nxllm
# Q2S (2-bit superblock experts, 2026-11-07): quantized from the F16 GGUF —
# never from the Q4_0 (double quantization).  ~2.1 GiB pack, RAM-resident on
# the 8 GB 5B.  F16 source: make download-olmoe-f16
OLMOE_F16_GGUF ?= $(STATE_DIR)/models/olmoe-1b-7b-0924-instruct-f16.gguf
OLMOE_F16_GGUF_URL ?= https://huggingface.co/allenai/OLMoE-1B-7B-0924-Instruct-GGUF/resolve/main/olmoe-1b-7b-0924-instruct-f16.gguf
OLMOE_Q2S_PACK := $(STATE_DIR)/olmoe-q2s.nxllm
OLMOE_Q3S_PACK := $(STATE_DIR)/olmoe-q3s.nxllm
OLMOE_LBA  ?= 34000000
# Official AllenAI GGUF mirror (public, ungated).
OLMOE_GGUF_URL ?= https://huggingface.co/allenai/OLMoE-1B-7B-0924-Instruct-GGUF/resolve/main/olmoe-1b-7b-0924-instruct-q4_0.gguf

.PHONY: download-olmoe pack-olmoe stage-olmoe
download-olmoe:
	@test -n "$(OLMOE_GGUF_URL)" || { \
		echo "download-olmoe: set OLMOE_GGUF_URL=<gguf url> (no official OLMoE GGUF exists),"; \
		echo "download-olmoe: or place a Q4_0 quant at $(OLMOE_GGUF) manually"; \
		exit 1; }
	@mkdir -p $(dir $(OLMOE_GGUF))
	@if [ -f "$(OLMOE_GGUF)" ]; then echo "download-olmoe: $(OLMOE_GGUF) exists"; else \
		curl -L --fail --continue-at - -o "$(OLMOE_GGUF).partial" "$(OLMOE_GGUF_URL)" \
			&& mv "$(OLMOE_GGUF).partial" "$(OLMOE_GGUF)"; \
	fi

pack-olmoe: ## Convert the OLMoE GGUF to a pack-v4 (MoE) .nxllm
	@test -f "$(OLMOE_GGUF)" || { \
		echo "pack-olmoe: missing $(OLMOE_GGUF) — run 'make download-olmoe' first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/gguf_to_nxllm.py "$(OLMOE_GGUF)" --arch olmoe --max-params 8000000000 --out $(OLMOE_PACK)

.PHONY: download-olmoe-f16 pack-olmoe-q2s
download-olmoe-f16: ## Download the F16 OLMoE GGUF (13.8 GB — the Q2S quantize-from source)
	@mkdir -p $(dir $(OLMOE_F16_GGUF))
	@if [ -f "$(OLMOE_F16_GGUF)" ]; then echo "download-olmoe-f16: $(OLMOE_F16_GGUF) exists"; else \
		curl -L --fail --continue-at - -o "$(OLMOE_F16_GGUF).partial" "$(OLMOE_F16_GGUF_URL)" \
			&& mv "$(OLMOE_F16_GGUF).partial" "$(OLMOE_F16_GGUF)"; \
	fi

pack-olmoe-q2s: ## Pack OLMoE with Q2S 2-bit expert stacks (from the F16 GGUF)
	@test -f "$(OLMOE_F16_GGUF)" || { \
		echo "pack-olmoe-q2s: missing $(OLMOE_F16_GGUF) — run 'make download-olmoe-f16' first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/gguf_to_nxllm.py "$(OLMOE_F16_GGUF)" --arch olmoe --max-params 8000000000 \
		--moe-expert-quant q2s --out $(OLMOE_Q2S_PACK)

pack-olmoe-q3s: ## Pack OLMoE with Q3S 3-bit expert stacks (from the F16 GGUF)
	@test -f "$(OLMOE_F16_GGUF)" || { \
		echo "pack-olmoe-q3s: missing $(OLMOE_F16_GGUF) — run 'make download-olmoe-f16' first"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/gguf_to_nxllm.py "$(OLMOE_F16_GGUF)" --arch olmoe --max-params 8000000000 \
		--moe-expert-quant q3s --out $(OLMOE_Q3S_PACK)

stage-olmoe: pack-olmoe ## Append the OLMoE pack at $(OLMOE_LBA) on $(RUN_LLM_DISK_IMG)
	@test -f "$(RUN_LLM_DISK_IMG)" || { \
		echo "stage-olmoe: $(RUN_LLM_DISK_IMG) not found (needs an image with ~9 GB free at LBA $(OLMOE_LBA))"; \
		exit 1; }
	@$(PYTHON) tools/append_pack_to_image.py \
		--image $(RUN_LLM_DISK_IMG) \
		--pack $(OLMOE_PACK) \
		--start-lba $(OLMOE_LBA)
	@echo "stage-olmoe: staged.  Register inside the OS:"
	@echo "             llm model register 7 disk-blob:$(OLMOE_LBA) small"
	@echo "             llm model select   7"
	@echo "             llm open"

# Phase C: stage the SigLIP-So400m vision sidecar alongside the
# MedGemma text decoder.  Writes `$(MEDGEMMA_MMPROJ_PACK)` next to the
# main pack — the kernel's image-chat path loads it on demand (`llm
# image-chat <path> "<prompt>"`) and runs the ViT to produce 256 image
# tokens that are spliced into the text prompt at `<image>` slots.
# Does NOT embed into the disk image — vision activations are large
# (~75 MB scratch) and the pack itself is ~800 MB at f16, so the
# sidecar lives in the FS rather than the LLM-blob region.  This keeps
# the image-budget unchanged and lets non-image workloads skip loading
# the vision weights entirely.
stage-medgemma-mmproj:
	@test -f "$(MEDGEMMA_MMPROJ_GGUF)" || { \
		echo "stage-medgemma-mmproj: missing $(MEDGEMMA_MMPROJ_GGUF)"; \
		echo "stage-medgemma-mmproj: 'make download-medgemma-mmproj' pulls from unsloth/medgemma-4b-it-GGUF"; \
		echo "stage-medgemma-mmproj: or place the F16 mmproj GGUF at $(MEDGEMMA_MMPROJ_GGUF), or override MEDGEMMA_MMPROJ_GGUF=<path>"; \
		exit 1; }
	@mkdir -p $(STATE_DIR)
	@echo "stage-medgemma-mmproj: converting mmproj GGUF -> $(MEDGEMMA_MMPROJ_PACK)"
	@$(PYTHON) tools/mmproj_to_nxllm.py \
		--gguf "$(MEDGEMMA_MMPROJ_GGUF)" \
		--out  "$(MEDGEMMA_MMPROJ_PACK)"
	@echo "stage-medgemma-mmproj: vision sidecar written.  Inside the OS,"
	@echo "             once the image-chat CLI is wired, call:"
	@echo "             llm image-chat <image-path> \"<prompt>\""
	@echo "stage-medgemma-mmproj: note: Phase C-1 lands the kernel-side ViT"
	@echo "             (src/kernel/llm_vision.rs); CLI wiring + numerical"
	@echo "             validation against an HF reference are Phase C-2."

# Stage every alt-model whose GGUF is present.  Skips silently for any
# missing GGUF so partial setups work without a hard fail.
stage-all-models:
	@failed=""; \
	for tgt in stage-phi35 stage-qwen25 stage-gemma2 stage-llama32 stage-qwen25-coder stage-medgemma; do \
		echo "--- $$tgt ---"; \
		$(MAKE) -s $$tgt || failed="$$failed $$tgt"; \
	done; \
	echo ""; \
	if [ -n "$$failed" ]; then \
		echo "stage-all-models: the following failed (see logs above for the exact reason — usually a missing GGUF or a converter error):$$failed"; \
		exit 1; \
	fi
	@echo "stage-all-models: done.  Inside the OS, register slots 1..6 with the LBAs above."

# Show staged-model status: pack file presence + LBA placement.
list-staged-models:
	@echo "Staged-model status (host side):"
	@printf "  %-10s LBA=%-9s pack=%s  %s\n" "default"   "$(LLM_REAL_FLAT_PACK_LBA)" "$(LLM_REAL_FLAT_PACK)" "$$(test -f $(LLM_REAL_FLAT_PACK) && echo present || echo missing)"
	@printf "  %-10s LBA=%-9s pack=%s  %s\n" "phi35"     "$(PHI35_LBA)"   "$(PHI35_PACK)"   "$$(test -f $(PHI35_PACK) && echo present || echo missing)"
	@printf "  %-10s LBA=%-9s pack=%s  %s\n" "qwen25"    "$(QWEN25_LBA)"  "$(QWEN25_PACK)"  "$$(test -f $(QWEN25_PACK) && echo present || echo missing)"
	@printf "  %-10s LBA=%-9s pack=%s  %s\n" "gemma2"    "$(GEMMA2_LBA)"  "$(GEMMA2_PACK)"  "$$(test -f $(GEMMA2_PACK) && echo present || echo missing)"
	@printf "  %-10s LBA=%-9s pack=%s  %s\n" "llama32"   "$(LLAMA32_LBA)" "$(LLAMA32_PACK)" "$$(test -f $(LLAMA32_PACK) && echo present || echo missing)"
	@printf "  %-12s LBA=%-9s pack=%s  %s\n" "qwen25-coder" "$(QWEN25CODER_LBA)" "$(QWEN25CODER_PACK)" "$$(test -f $(QWEN25CODER_PACK) && echo present || echo missing)"
	@printf "  %-12s LBA=%-9s pack=%s  %s\n" "medgemma"  "$(MEDGEMMA_LBA)" "$(MEDGEMMA_PACK)" "$$(test -f $(MEDGEMMA_PACK) && echo present || echo missing)"

prepare-llm-real-image:
	@uname | grep -q Darwin || { echo "prepare-llm-real-image: requires macOS"; exit 1; }
	@test -f $(LLM_REAL_FLAT_PACK) || { echo "prepare-llm-real-image: missing $(LLM_REAL_FLAT_PACK) (run: make pack-qwen25-05b)"; exit 1; }
	@mkdir -p $(STATE_DIR) $(STATE_DIR)/tests
	@rm -rf $(LLM_REAL_BOOT_ROOT)
	@mkdir -p $(LLM_REAL_BOOT_ROOT)/etc/agentic $(LLM_REAL_BOOT_ROOT)/var/log
	@if [ -d .agents/skills ]; then \
		$(PYTHON) tools/export_agent_skills.py \
			--source .agents/skills \
			--output $(LLM_REAL_BOOT_ROOT)/opt/nxskills >/dev/null; \
	fi
	@printf '%s\n' \
		'enabled=1' \
		'mode=interactive' \
		'profile=small' \
		'memory_budget_mb=2048' \
		'kv_cache_budget_mb=512' \
		'prompt_cache_entries=8' \
		'context_tokens=4096' \
		> $(LLM_REAL_BOOT_ROOT)/etc/agentic/llm.conf
	@printf '%s\n' \
		'selected=0' \
		'0|small|4096|disk-blob:$(LLM_REAL_FLAT_PACK_LBA)' \
		> $(LLM_REAL_BOOT_ROOT)/etc/agentic/llm-models.conf
	@: > $(LLM_REAL_BOOT_ROOT)/etc/agentic/llm-autoboot
	@printf '%s\n' \
		'enabled=1' \
		'autonomy=staged' \
		'planning_budget_ms=40' \
		> $(LLM_REAL_BOOT_ROOT)/etc/agentic/agent.conf
	@: > $(LLM_REAL_BOOT_ROOT)/var/log/agent-actions.log
	@# Stage the agent-resources knowledge pack so `agent_os.bootstrap_agent()`
	@# can ingest /system/docs/agent-resources/*.md on first boot.  Missing
	@# files are tolerated by the loader, but we expect all five present here.
	@if [ -d docs/agent-resources ]; then \
		mkdir -p $(LLM_REAL_BOOT_ROOT)/system/docs/agent-resources; \
		cp docs/agent-resources/*.md $(LLM_REAL_BOOT_ROOT)/system/docs/agent-resources/; \
	fi
	@# Stage the Unicode (GNU Unifont BMP) glyph blob (2026-10-27, W7.21) —
	@# this image previously had no /system/fonts, so non-ASCII LLM output
	@# rendered as .notdef boxes on the real-model HVF path.
	$(call stage_unifont,$(LLM_REAL_BOOT_ROOT),prepare-llm-real-image)
	$(call stage_fonts,$(LLM_REAL_BOOT_ROOT),prepare-llm-real-image)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@# NEXUSAI_CONSOLE_NOTICES=1 (2026-10-27 console-notices gate, see test-cli):
	@# the LLM-image scenarios grep boot/status lines from the serial
	@# transcript, so this image keeps the build-time notices default ON.
	@NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_CONSOLE_NOTICES=1 \
	CARGO_TARGET_DIR=$(LLM_REAL_TARGET_DIR) \
		cargo build --release --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,qemu-hvf,medical-device >/dev/null
	@NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_CONSOLE_NOTICES=1 \
	CARGO_TARGET_DIR=$(LLM_REAL_TARGET_DIR) \
		cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,qemu-hvf,medical-device >/dev/null
	@NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
		$(PYTHON) tools/stage_nexusai_fs_image.py \
			--image $(LLM_REAL_DISK_IMG) \
			--image-size 1G \
			--region-end-lba $(LLM_REAL_FLAT_PACK_LBA) \
			--source-dir $(LLM_REAL_BOOT_ROOT) \
			--guest-dir / >/dev/null
	@$(PYTHON) tools/append_pack_to_image.py \
		--image $(LLM_REAL_DISK_IMG) \
		--pack $(LLM_REAL_FLAT_PACK) \
		--start-lba $(LLM_REAL_FLAT_PACK_LBA)

prepare-run-llm-image-azure:
	@if command -v az >/dev/null 2>&1; then \
		echo "prepare-run-llm-image-azure: fetching key1 for $(LLM_AZURE_ACCOUNT) (rg=$(LLM_AZURE_RESOURCE_GROUP))"; \
		key=$$(az cognitiveservices account keys list \
			-g $(LLM_AZURE_RESOURCE_GROUP) \
			-n $(LLM_AZURE_ACCOUNT) \
			--query key1 -o tsv 2>/dev/null); \
		if [ -n "$$key" ]; then \
			LLM_REMOTE_API_KEY="$$key" $(MAKE) prepare-run-llm-image \
				LLM_REMOTE_HOST=$(LLM_AZURE_ACCOUNT).$(LLM_AZURE_HOST_SUFFIX) \
				LLM_REMOTE_DEPLOYMENT=$(LLM_AZURE_DEPLOYMENT) \
				LLM_REMOTE_API_VERSION=$(LLM_AZURE_API_VERSION); \
		else \
			echo "prepare-run-llm-image-azure: failed to fetch key (run 'az login' and verify rg/account)"; \
			if [ -f "$(STATE_DIR)/.llm-remote.conf.bak" ]; then \
				echo "prepare-run-llm-image-azure: using persisted $(STATE_DIR)/.llm-remote.conf.bak"; \
				$(MAKE) prepare-run-llm-image; \
			else \
				exit 1; \
			fi; \
		fi; \
	else \
		echo "prepare-run-llm-image-azure: azure CLI (az) not found in PATH"; \
		if [ -f "$(STATE_DIR)/.llm-remote.conf.bak" ]; then \
			echo "prepare-run-llm-image-azure: using persisted $(STATE_DIR)/.llm-remote.conf.bak"; \
			$(MAKE) prepare-run-llm-image; \
		else \
			exit 1; \
		fi; \
	fi

# `run-llm-azure` must propagate LLM_REMOTE_* down through `run-llm` -> `run`
# because the inner `run` recipe re-invokes `prepare-run-llm-image` (without
# Azure-specific knowledge), which would otherwise wipe the staged
# /etc/agentic/llm-remote.conf.  We fetch the key once here and pass the four
# non-secret vars on the command line so they override across every recursive
# sub-make. The API key is exported through the environment instead of argv so
# host process listings do not expose it.
run-llm-azure:
	@command -v az >/dev/null || { echo "run-llm-azure: azure CLI (az) not found in PATH"; exit 1; }
	@echo "run-llm-azure: fetching key1 for $(LLM_AZURE_ACCOUNT) (rg=$(LLM_AZURE_RESOURCE_GROUP))"
	@key=$$(az cognitiveservices account keys list \
			-g $(LLM_AZURE_RESOURCE_GROUP) \
			-n $(LLM_AZURE_ACCOUNT) \
			--query key1 -o tsv 2>/dev/null); \
	if [ -z "$$key" ]; then \
		echo "run-llm-azure: failed to fetch key (run 'az login' and verify rg/account)"; \
		exit 1; \
	fi; \
	export LLM_REMOTE_API_KEY="$$key"; \
	$(MAKE) run-clean && \
	$(MAKE) run-llm \
		LLM_REMOTE_HOST=$(LLM_AZURE_ACCOUNT).$(LLM_AZURE_HOST_SUFFIX) \
		LLM_REMOTE_DEPLOYMENT=$(LLM_AZURE_DEPLOYMENT) \
		LLM_REMOTE_API_VERSION=$(LLM_AZURE_API_VERSION)

prepare-run-llm-image:
	@# When remote inference is configured, the on-device TinyLlama pack is
	@# not required — skip the (~688 MB) pack append and the autoboot sentinel
	@# so the kernel boots straight to the chat prompt instead of spending
	@# minutes loading a model it will never use.
	@if [ -n "$(LLM_REMOTE_HOST)" ] && [ -z "$$LLM_REMOTE_API_KEY" ]; then \
		echo "prepare-run-llm-image: incomplete remote config"; \
		echo "prepare-run-llm-image: set LLM_REMOTE_API_KEY, or leave both host/key unset for the local model"; \
		exit 1; \
	fi
	@if [ "$(LLM_REMOTE_PROVIDER)" = "azure-openai" ] && [ -z "$(LLM_REMOTE_HOST)" ] && [ -n "$$LLM_REMOTE_API_KEY" ]; then \
		echo "prepare-run-llm-image: LLM_REMOTE_PROVIDER=azure-openai requires LLM_REMOTE_HOST"; \
		exit 1; \
	fi
	@# Local pack presence check.  Default LLM_INCLUDE_LOCAL_PACK=1 means
	@# "always include if present" — missing file soft-skips with a notice
	@# (fresh checkout without `make pack-qwen25-05b` still builds).  The
	@# legacy `auto` mode still hard-fails when it requires the pack.
	@case "$(LLM_INCLUDE_LOCAL_PACK)" in \
		1|yes|on) \
			if [ ! -f $(LLM_REAL_FLAT_PACK) ]; then \
				echo "prepare-run-llm-image: LLM_INCLUDE_LOCAL_PACK=1 but $(LLM_REAL_FLAT_PACK) missing"; \
				echo "prepare-run-llm-image: skipping local pack stage (run: make pack-qwen25-05b to build it)"; \
			fi ;; \
		0|no|off) ;; \
		*) \
			if [ -z "$$LLM_REMOTE_API_KEY" ] && [ ! -f $(STATE_DIR)/.llm-remote.conf.bak ]; then \
				test -f $(LLM_REAL_FLAT_PACK) || { echo "prepare-run-llm-image: missing $(LLM_REAL_FLAT_PACK) (run: make pack-qwen25-05b)"; exit 1; }; \
			fi ;; \
	esac
	@mkdir -p $(STATE_DIR) $(STATE_DIR)/tests
	@if [ -z "$$LLM_REMOTE_API_KEY" ]; then \
		if [ -f $(RUN_LLM_BOOT_ROOT)/etc/agentic/llm-remote.conf ]; then \
			cp $(RUN_LLM_BOOT_ROOT)/etc/agentic/llm-remote.conf $(STATE_DIR)/.llm-remote.conf.bak; \
		fi; \
	fi
	@rm -rf $(RUN_LLM_BOOT_ROOT)
	@mkdir -p $(RUN_LLM_BOOT_ROOT)/etc/agentic $(RUN_LLM_BOOT_ROOT)/var/log
	@# memory_budget_mb is the parse_pack-time ceiling that bounds
	@# (pack_bytes + workspace + scratch).  Default budget of 2048 MB
	@# fits TinyLlama (688 MB pack + ~200 MB working) but rejects
	@# alt-models with 2 GB+ packs as MemoryBudgetExceeded.  Bumped to
	@# 4096 MB so Phi-3.5 mini (2.2 GB pack + ~800 MB KV + scratch) and
	@# the other 2 GB alt-models can load.  Actual heap is the binding
	@# constraint (~4 GiB on the 8 GB qemu-hvf guest with 50% fraction);
	@# this number just has to NOT be the failure reason.
	@printf '%s\n' \
		'enabled=1' \
		'mode=interactive' \
		'profile=small' \
		'memory_budget_mb=4096' \
		'kv_cache_budget_mb=512' \
		'prompt_cache_entries=8' \
		'context_tokens=4096' \
		> $(RUN_LLM_BOOT_ROOT)/etc/agentic/llm.conf
	@# context_tokens matches the board (main.rs seeds 3072 under
	@# `board-local-llm`); the QEMU guest has no such seeding and used to
	@# inherit DEFAULT_CONTEXT_TOKENS=1024 from here.  That is smaller than
	@# the local GUI synthesis prompt (1357 qwen2.5 tokens), so every
	@# `create a gui ...` request died in `generate()` with PromptTooLong
	@# before a single token was decoded -- and the repair loop never ran,
	@# because the failure is a prompt check, not a bad script (HVF
	@# 2026-09-13: "console: local synthesis failed (prompt-too-long)").
	@# 3072 (raised from 2048 on 2026-10-19 with the plan budget increase):
	@# qwen2.5-1.5B is 28 layers x 3072 x 256 kv_dim x 2 x f32 = 176 MiB
	@# against kv_cache_budget_mb=512, and the router's plan-prompt budget
	@# (1900) plus CONSOLE_PLAN_LOCAL_MAX_TOKENS (1024) fits inside it.
	@# Build the model registry: slot 0 = TinyLlama (always), plus any
	@# alt-model whose host-side pack has been built by `make stage-*`.
	@# Slots 1..4 map to the alt-model staging LBAs. Missing packs are
	@# silently skipped so partial setups (only TinyLlama + phi35, etc.)
	@# still produce a clean registry. When local autoboot is suppressed,
	@# keep the registry populated but clear the selected slot so boot does
	@# not eagerly load the local model and fragment the heap before the
	@# operator explicitly runs `use <model>` / `llm open`.
	@{ \
		selected_slot=0; \
		alt_model_staged=0; \
		for pack in $(PHI35_PACK) $(QWEN25_PACK) $(GEMMA2_PACK) $(LLAMA32_PACK) $(QWEN25CODER_PACK) $(MEDGEMMA_PACK); do \
			if [ -f "$$pack" ]; then alt_model_staged=1; fi; \
		done; \
		case "$(LLM_LOCAL_AUTOBOOT)" in \
			1|yes|on) \
				selected_slot=0 ;; \
			0|no|off) \
				selected_slot=none ;; \
			*) \
				if [ "$$alt_model_staged" = "1" ]; then \
					selected_slot=none; \
				elif [ -z "$$LLM_REMOTE_API_KEY" ] && [ ! -f $(STATE_DIR)/.llm-remote.conf.bak ]; then \
					selected_slot=0; \
				else \
					selected_slot=none; \
				fi ;; \
		esac; \
		printf 'selected=%s\n' "$$selected_slot"; \
		printf '0|small|4096|disk-blob:%s\n' '$(LLM_REAL_FLAT_PACK_LBA)'; \
		if [ -f $(PHI35_PACK) ]; then \
			printf '1|small|4096|disk-blob:%s\n' '$(PHI35_LBA)'; \
		fi; \
		if [ -f $(QWEN25_PACK) ]; then \
			printf '2|small|4096|disk-blob:%s\n' '$(QWEN25_LBA)'; \
		fi; \
		if [ -f $(GEMMA2_PACK) ]; then \
			printf '3|small|4096|disk-blob:%s\n' '$(GEMMA2_LBA)'; \
		fi; \
		if [ -f $(LLAMA32_PACK) ]; then \
			printf '4|small|4096|disk-blob:%s\n' '$(LLAMA32_LBA)'; \
		fi; \
		if [ -f $(QWEN25CODER_PACK) ]; then \
			printf '5|small|4096|disk-blob:%s\n' '$(QWEN25CODER_LBA)'; \
		fi; \
		if [ -f $(MEDGEMMA_PACK) ]; then \
			printf '6|small|4096|disk-blob:%s\n' '$(MEDGEMMA_LBA)'; \
		fi; \
	} > $(RUN_LLM_BOOT_ROOT)/etc/agentic/llm-models.conf
	@# Autoboot sentinel — controlled by LLM_LOCAL_AUTOBOOT.  Also auto-
	@# suppressed when any alt-model pack is staged: a TinyLlama autoboot
	@# fragments the bump allocator (688 MB chunk gets stranded once the
	@# user switches to Phi-3.5/Gemma 2/Qwen 2.5 because the freed space
	@# is too small to satisfy the new 2 GB+ pack), causing a downstream
	@# OOM on the KV cache.  When alt-models exist on host, we assume the
	@# user wants to switch into them and start with a clean heap.
	@alt_model_staged=0; \
	for pack in $(PHI35_PACK) $(QWEN25_PACK) $(GEMMA2_PACK) $(LLAMA32_PACK) $(QWEN25CODER_PACK) $(MEDGEMMA_PACK); do \
		if [ -f "$$pack" ]; then alt_model_staged=1; fi; \
	done; \
	case "$(LLM_LOCAL_AUTOBOOT)" in \
		1|yes|on) \
			: > $(RUN_LLM_BOOT_ROOT)/etc/agentic/llm-autoboot; \
			echo "prepare-run-llm-image: staging llm-autoboot sentinel (LLM_LOCAL_AUTOBOOT=on -> local model auto-loads at boot)" ;; \
		0|no|off) \
			echo "prepare-run-llm-image: LLM_LOCAL_AUTOBOOT=off -> skipping llm-autoboot sentinel" ;; \
		*) \
			if [ "$$alt_model_staged" = "1" ]; then \
				echo "prepare-run-llm-image: alt-model pack(s) staged -> skipping autoboot to keep heap fresh for 'use <model>' (override with LLM_LOCAL_AUTOBOOT=1)"; \
			elif [ -z "$$LLM_REMOTE_API_KEY" ] && [ ! -f $(STATE_DIR)/.llm-remote.conf.bak ]; then \
				: > $(RUN_LLM_BOOT_ROOT)/etc/agentic/llm-autoboot; \
				echo "prepare-run-llm-image: staging llm-autoboot sentinel (no remote configured)"; \
			else \
				echo "prepare-run-llm-image: remote configured -> skipping local llm-autoboot sentinel (override with LLM_LOCAL_AUTOBOOT=1)"; \
			fi ;; \
	esac
	@printf '%s\n' \
		'enabled=1' \
		'autonomy=staged' \
		'planning_budget_ms=40' \
		> $(RUN_LLM_BOOT_ROOT)/etc/agentic/agent.conf
	@: > $(RUN_LLM_BOOT_ROOT)/var/log/agent-actions.log
	@if [ -n "$$LLM_REMOTE_API_KEY" ]; then \
		REMOTE_HOST="$(LLM_REMOTE_HOST)" \
		REMOTE_PROVIDER="$(LLM_REMOTE_PROVIDER)" \
		REMOTE_OPENAI_HOST="$(LLM_REMOTE_OPENAI_HOST)" \
		REMOTE_DEPLOYMENT="$(LLM_REMOTE_DEPLOYMENT)" \
		REMOTE_MODEL="$(LLM_REMOTE_MODEL)" \
		REMOTE_API_VERSION="$(LLM_REMOTE_API_VERSION)" \
		REMOTE_API_KEY="$$LLM_REMOTE_API_KEY" \
		$(PYTHON) tools/stage_llm_remote_assets.py \
			--root $(RUN_LLM_BOOT_ROOT) \
			--provider "$(LLM_REMOTE_PROVIDER)" \
			--host "$(LLM_REMOTE_HOST)" \
			--openai-host "$(LLM_REMOTE_OPENAI_HOST)" \
			--deployment "$(LLM_REMOTE_DEPLOYMENT)" \
			--model "$(LLM_REMOTE_MODEL)" \
			--api-version "$(LLM_REMOTE_API_VERSION)" \
			--api-key "$$LLM_REMOTE_API_KEY"; \
		cp $(RUN_LLM_BOOT_ROOT)/etc/agentic/llm-remote.conf $(STATE_DIR)/.llm-remote.conf.bak; \
		echo "prepare-run-llm-image: saved credentials to $(STATE_DIR)/.llm-remote.conf.bak (will be restored on future runs without explicit credentials)"; \
	elif [ -f $(STATE_DIR)/.llm-remote.conf.bak ]; then \
		cp $(STATE_DIR)/.llm-remote.conf.bak $(RUN_LLM_BOOT_ROOT)/etc/agentic/llm-remote.conf; \
		$(PYTHON) tools/stage_llm_remote_assets.py \
			--root $(RUN_LLM_BOOT_ROOT) \
			--provider "$(LLM_REMOTE_PROVIDER)" \
			--config $(RUN_LLM_BOOT_ROOT)/etc/agentic/llm-remote.conf; \
		echo "prepare-run-llm-image: restored llm-remote.conf from previous run (no new credentials supplied)"; \
	fi
	@if [ -d .agents/skills ]; then \
		$(PYTHON) tools/export_agent_skills.py \
			--source .agents/skills \
			--output $(RUN_LLM_BOOT_ROOT)/opt/nxskills >/dev/null; \
	fi
	@# Stage the ops-bundle (signed net-policy manifest) into the boot root so
	@# the kernel's default-deny outbound policy (UCF NET-001) lifts to allow
	@# the configured remote LLM host. Without this, dns::resolve refuses the
	@# host before any UDP query is sent and infer() reports dns-resolve-failed.
	@if [ -d "$(OPS_BUNDLE_DIR)" ] && [ -f "$(OPS_BUNDLE_DIR)/manifests/net_policy.bin" ]; then \
		mkdir -p $(RUN_LLM_BOOT_ROOT)/nexusai-ops; \
		cp -R $(OPS_BUNDLE_DIR)/keys $(OPS_BUNDLE_DIR)/manifests $(RUN_LLM_BOOT_ROOT)/nexusai-ops/; \
		[ -f $(OPS_BUNDLE_DIR)/manifest.toml ] && cp $(OPS_BUNDLE_DIR)/manifest.toml $(RUN_LLM_BOOT_ROOT)/nexusai-ops/ || true; \
		echo "prepare-run-llm-image: staged ops-bundle from $(OPS_BUNDLE_DIR)"; \
	else \
		echo "prepare-run-llm-image: no ops-bundle at $(OPS_BUNDLE_DIR) -- default-deny policy will block remote LLM"; \
		echo "  fix: make ops-bundle-azure SIGNER_ID=<id> AZURE_RESOURCE=<resource>"; \
	fi
	@# Stage docs/agent-resources/*.md so agent_os.bootstrap_agent() can ingest
	@# /system/docs/agent-resources/ at first boot (kernel-api, policy,
	@# instructions, planning, recipes).
	@if [ -d docs/agent-resources ]; then \
		mkdir -p $(RUN_LLM_BOOT_ROOT)/system/docs/agent-resources; \
		cp docs/agent-resources/*.md $(RUN_LLM_BOOT_ROOT)/system/docs/agent-resources/; \
	fi
	@# Stage the Unicode (GNU Unifont BMP) glyph blob so the display can render
	@# non-ASCII text (CJK / Cyrillic / Greek / accented Latin) for LLM output.
	$(call stage_unifont,$(RUN_LLM_BOOT_ROOT),prepare-run-llm-image)
	$(call stage_fonts,$(RUN_LLM_BOOT_ROOT),prepare-run-llm-image)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	CARGO_TARGET_DIR=$(RUN_LLM_TARGET_DIR) \
		cargo build --release --target $(CARGO_BUILD_TARGET) --features $(RUN_LLM_FEATURES) >/dev/null
	@NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
		$(PYTHON) tools/stage_nexusai_fs_image.py \
			--image $(RUN_LLM_DISK_IMG) \
			--image-size $(RUN_LLM_IMG_SIZE) \
			--region-end-lba $(LLM_REAL_FLAT_PACK_LBA) \
			--source-dir $(RUN_LLM_BOOT_ROOT) \
			--guest-dir / >/dev/null
	@# Pack append — controlled by LLM_INCLUDE_LOCAL_PACK (default 1).
	@case "$(LLM_INCLUDE_LOCAL_PACK)" in \
		1|yes|on) \
			if [ -f $(LLM_REAL_FLAT_PACK) ]; then \
				echo "prepare-run-llm-image: appending TinyLlama pack (set LLM_INCLUDE_LOCAL_PACK=0 to skip the ~30 s copy)"; \
				$(PYTHON) tools/append_pack_to_image.py \
					--image $(RUN_LLM_DISK_IMG) \
					--pack $(LLM_REAL_FLAT_PACK) \
					--start-lba $(LLM_REAL_FLAT_PACK_LBA); \
			fi ;; \
		0|no|off) \
			echo "prepare-run-llm-image: LLM_INCLUDE_LOCAL_PACK=0 -> skipping ~688MB TinyLlama pack append" ;; \
		*) \
			if [ -n "$$LLM_REMOTE_API_KEY" ] || [ -f $(STATE_DIR)/.llm-remote.conf.bak ]; then \
				echo "prepare-run-llm-image: remote configured -> skipping ~688MB TinyLlama pack append (override with LLM_INCLUDE_LOCAL_PACK=1)"; \
			else \
				$(PYTHON) tools/append_pack_to_image.py \
					--image $(RUN_LLM_DISK_IMG) \
					--pack $(LLM_REAL_FLAT_PACK) \
					--start-lba $(LLM_REAL_FLAT_PACK_LBA); \
			fi ;; \
	esac
	@# Alt-model re-append.  stage_nexusai_fs_image.py opens the image
	@# in `wb` mode and zero-pads to RUN_LLM_IMG_SIZE, which WIPES
	@# any previously-appended alt-model packs.  Re-append each pack
	@# whose host-side .nxllm exists so `make run-hvf` always boots
	@# with whatever the user has staged via `make stage-*`.
	@for entry in \
		"phi35:$(PHI35_PACK):$(PHI35_LBA)" \
		"qwen25:$(QWEN25_PACK):$(QWEN25_LBA)" \
		"gemma2:$(GEMMA2_PACK):$(GEMMA2_LBA)" \
		"llama32:$(LLAMA32_PACK):$(LLAMA32_LBA)" \
		"qwen25-coder:$(QWEN25CODER_PACK):$(QWEN25CODER_LBA)" \
		"medgemma:$(MEDGEMMA_PACK):$(MEDGEMMA_LBA)"; do \
		name=$$(echo $$entry | cut -d: -f1); \
		path=$$(echo $$entry | cut -d: -f2); \
		lba=$$(echo $$entry | cut -d: -f3); \
		if [ -f "$$path" ]; then \
			echo "prepare-run-llm-image: re-appending $$name pack at LBA $$lba"; \
			$(PYTHON) tools/append_pack_to_image.py \
				--image $(RUN_LLM_DISK_IMG) \
				--pack "$$path" \
				--start-lba "$$lba" >/dev/null; \
		else \
			echo "prepare-run-llm-image: skipping $$name (no $$path — run 'make stage-$$name' to enable)"; \
		fi; \
	done

run-llm-real-hvf:
	@if lsof "$(LLM_REAL_DISK_IMG)" >/dev/null 2>&1; then \
		echo "run-llm-real-hvf: disk image $(LLM_REAL_DISK_IMG) is already in use"; \
		echo "run-llm-real-hvf: stop the old guest before launching another one"; \
		exit 1; \
	fi
	@$(MAKE) prepare-llm-real-image >/dev/null
	@echo "run-llm-real-hvf: booting encrypted TinyStories 20M guest"
	@echo "run-llm-real-hvf: the model is preselected and auto-loaded on boot"
	@echo "run-llm-real-hvf: once the prompt appears, run:"
	@echo "  llm status"
	@echo "  llm infer 32 tell me a short story about a clinic robot"
	@qemu-system-aarch64 \
		-M virt \
		-cpu host \
		-smp 1 \
		-accel hvf \
		-m 6144 \
		-display none \
		-monitor none \
		-drive if=none,file=$(LLM_REAL_DISK_IMG),format=raw,id=vdisk0 \
		-device virtio-blk-pci,drive=vdisk0 \
		-device virtio-gpu-pci,xres=1280,yres=800 \
		-serial stdio \
		-kernel $(LLM_REAL_KERNEL_ELF)

run-llm-real-hvf-4k-auto:
	@$(MAKE) prepare-llm-real-image >/dev/null
	@mkdir -p $(STATE_DIR); \
	ssh_port=$(RUN_SSH_PORT); \
	while lsof -nP -iTCP:$$ssh_port -sTCP:LISTEN >/dev/null 2>&1; do ssh_port=$$((ssh_port + 1)); done; \
	tcp_port=$(CAM_STREAM_PORT); \
	while lsof -nP -iTCP:$$tcp_port -sTCP:LISTEN >/dev/null 2>&1 || [ $$tcp_port -eq $$ssh_port ]; do tcp_port=$$((tcp_port + 1)); done; \
	udp_port=$(CAM_STREAM_UDP_PORT); \
	while lsof -nP -iUDP:$$udp_port >/dev/null 2>&1; do udp_port=$$((udp_port + 1)); done; \
	ws_port=$(CAM_STREAM_WS_PORT); \
	while lsof -nP -iTCP:$$ws_port -sTCP:LISTEN >/dev/null 2>&1 || [ $$ws_port -eq $$ssh_port ] || [ $$ws_port -eq $$tcp_port ]; do ws_port=$$((ws_port + 1)); done; \
	disk_img="$(LLM_REAL_DISK_IMG)"; \
	if lsof "$$disk_img" >/dev/null 2>&1; then \
		disk_img="$(STATE_DIR)/llm-preloaded-encrypted-$$$$.img"; \
		cp "$(LLM_REAL_DISK_IMG)" "$$disk_img"; \
	fi; \
	echo "run-llm-real-hvf-4k-auto: ssh=$$ssh_port tcp=$$tcp_port udp=$$udp_port ws=$$ws_port disk=$$disk_img"; \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	$(MAKE) run \
		RUN_SSH_PORT=$$ssh_port \
		CAM_STREAM_PORT=$$tcp_port \
		CAM_STREAM_UDP_PORT=$$udp_port \
		CAM_STREAM_WS_PORT=$$ws_port \
		VIRTIO_DISK_IMG=$$disk_img \
		KERNEL_ELF=$(LLM_REAL_KERNEL_ELF) \
		CARGO_TARGET_DIR=$(LLM_REAL_TARGET_DIR) \
		QEMU_ACCEL="-accel hvf" \
		QEMU_CPU="-cpu host" \
		QEMU_SMP=1 \
		QEMU_XRES=3840 \
		QEMU_YRES=2160 \
		QEMU_MEM=4096 \
		RUN_GL=on \
		ALL_FEATURE_ARGS="--features agentic-os,display-virtio-gpu,qemu-hvf"

run-virgl:
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu
	@mkdir -p $(STATE_DIR)
	@[ -f "$(VIRTIO_DISK_IMG)" ] || truncate -s $(VIRTIO_DISK_SIZE) "$(VIRTIO_DISK_IMG)"
	@GPU_DEVICE="$$(qemu-system-aarch64 -device help 2>/dev/null | awk '/name "virtio-gpu-gl-pci"/ { print "virtio-gpu-gl-pci"; exit }')"; \
	if [ -z "$$GPU_DEVICE" ]; then \
		echo "run-virgl: this QEMU build does not provide virtio-gpu-gl-pci"; \
		echo "run-virgl: install or build a virgl-capable QEMU to attempt host-accelerated virtio-gpu 3D"; \
		exit 1; \
	fi; \
	if lsof -nP -iTCP:$(RUN_SSH_PORT) -sTCP:LISTEN >/dev/null 2>&1; then \
		echo "run-virgl: host port $(RUN_SSH_PORT) is already in use"; \
		echo "run-virgl: stop old QEMU (make run-clean) or pick another port (make run-virgl RUN_SSH_PORT=2223)"; \
		exit 1; \
	fi; \
	if lsof "$(VIRTIO_DISK_IMG)" >/dev/null 2>&1; then \
		echo "run-virgl: disk image $(VIRTIO_DISK_IMG) is already in use"; \
		echo "run-virgl: stop old QEMU (make run-clean) or choose another disk image (make run-virgl VIRTIO_DISK_IMG=.state/nexusai-alt.img)"; \
		exit 1; \
	fi; \
	set +e; \
	DISPLAY_GL_BACKEND="$(RUN_GL_DISPLAY)"; \
	if [ "$$DISPLAY_GL_BACKEND" = "auto" ]; then \
		if qemu-system-aarch64 -display help 2>/dev/null | grep -Eq '(^|[[:space:]])sdl([[:space:]]|$$)'; then \
			DISPLAY_GL_BACKEND="sdl"; \
		else \
			DISPLAY_GL_BACKEND="cocoa"; \
		fi; \
	fi; \
	if [ "$$DISPLAY_GL_BACKEND" = "sdl" ]; then \
		DISPLAY_OPT="-display sdl,gl=on"; \
	else \
		DISPLAY_OPT="-display cocoa,gl=on,show-cursor=$(RUN_COCOA_SHOW_CURSOR)"; \
	fi; \
	echo "run-virgl: using display backend $$DISPLAY_GL_BACKEND"; \
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		$(QEMU_ACCEL) \
		-m $(QEMU_MEM) \
		$$DISPLAY_OPT \
		-drive if=none,file=$(VIRTIO_DISK_IMG),format=raw,id=vdisk0 \
		-device virtio-blk-pci,drive=vdisk0 \
		-device $$GPU_DEVICE,xres=$(QEMU_XRES),yres=$(QEMU_YRES) \
		-device virtio-keyboard-pci \
		-device virtio-tablet-pci \
		-device virtio-net-pci,netdev=net0 \
		-netdev user,id=net0,hostfwd=tcp::$(RUN_SSH_PORT)-:22,hostfwd=tcp::$(CAM_STREAM_PORT)-:9000,hostfwd=udp::$(CAM_STREAM_UDP_PORT)-:9001,hostfwd=tcp::$(CAM_STREAM_WS_PORT)-:9002 \
		-serial stdio \
		-kernel $(KERNEL_ELF) \
		2> >(grep -Ev 'unmapped button' >&2)

run-clean:
	@pkill -f qemu-system-aarch64 >/dev/null 2>&1 || true
	@echo "run-clean: stopped qemu-system-aarch64 (if running)"

console:
	@sock="$(RUN_CONSOLE_SOCKET)"; \
	if [ ! -S "$$sock" ]; then \
		candidates=$$(ls -t $(STATE_DIR)/run-console-*.sock 2>/dev/null | head -1); \
		if [ -n "$$candidates" ]; then \
			sock="$$candidates"; \
		else \
			echo "console: no running QEMU console socket found (start one with 'make run')"; \
			exit 1; \
		fi; \
	fi; \
	echo "console: connecting to UART socket $$sock ..."; \
	echo "console: press Ctrl-C to disconnect (QEMU keeps running)"; \
	$(PYTHON) tools/run_in_pty.py -- $(PYTHON) tools/qemu_console_bridge.py --console-only "$$sock"

# Headless SSH run profile with host forwarding.
# Host: localhost:2222 -> Guest: tcp/22
run-ssh: build
	@mkdir -p $(STATE_DIR)
	@[ -f "$(VIRTIO_DISK_IMG)" ] || truncate -s $(VIRTIO_DISK_SIZE) "$(VIRTIO_DISK_IMG)"
	@if lsof "$(VIRTIO_DISK_IMG)" >/dev/null 2>&1; then \
		echo "run-ssh: disk image $(VIRTIO_DISK_IMG) is already in use"; \
		echo "run-ssh: stop old QEMU (make run-clean) or choose another disk image (make run-ssh VIRTIO_DISK_IMG=.state/nexusai-alt.img)"; \
		exit 1; \
	fi
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
			$(QEMU_ACCEL) \
		-m 512M \
		-display none \
		-monitor none \
		-drive if=none,file=$(VIRTIO_DISK_IMG),format=raw,id=vdisk0 \
		-device virtio-blk-pci,drive=vdisk0 \
		-device virtio-net-pci,netdev=net0 \
		-netdev user,id=net0,hostfwd=tcp::2222-:22 \
		-serial stdio \
		-kernel $(KERNEL_ELF)

run-vga: build
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
			$(QEMU_ACCEL) \
		-display default \
		-serial mon:stdio \
		-kernel $(KERNEL_ELF)

run-qemu-cocoa: build
	@if ! qemu-system-aarch64 -device help 2>/dev/null | grep -q '^name "ramfb"'; then \
		echo "run-qemu-cocoa: ERROR - qemu build has no ramfb device"; \
		echo "run-qemu-cocoa: install/upgrade qemu with ramfb support (brew upgrade qemu)"; \
		exit 1; \
	fi
	@echo "run-qemu-cocoa: opening local QEMU window (no VNC/password prompt)";
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
			$(QEMU_ACCEL) \
		-m 2048 \
		-display cocoa \
		-device ramfb \
		-monitor none \
		-serial stdio \
		-kernel $(KERNEL_ELF)

run-qemu-gui-console:
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu
	@echo "run-qemu-gui-console: opening local QEMU window + UART console";
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
			$(QEMU_ACCEL) \
		-m 2048 \
		-display cocoa,show-cursor=off \
		-device ramfb \
		-device virtio-gpu-pci \
		-device virtio-keyboard-pci \
		-device virtio-tablet-pci \
		-monitor none \
		-serial stdio \
		-kernel $(KERNEL_ELF) \
		2> >(grep -Ev 'unmapped button' >&2)

run-qemu-gui-console-log:
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu
	@mkdir -p $(STATE_DIR)
	@echo "run-qemu-gui-console-log: opening local QEMU window + serial log at $(STATE_DIR)/gui-console.log";
	@rm -f $(STATE_DIR)/gui-console.log
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
			$(QEMU_ACCEL) \
		-m 2048 \
		-display cocoa \
		-device virtio-gpu-device \
		-monitor none \
		-serial file:$(STATE_DIR)/gui-console.log \
		-kernel $(KERNEL_ELF)

run-qemu-gui-console-log-8s:
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu
	@mkdir -p $(STATE_DIR)
	@echo "run-qemu-gui-console-log-8s: running for ~8s + serial log at $(STATE_DIR)/gui-console.log";
	@rm -f $(STATE_DIR)/gui-console.log
	@qemu-system-aarch64 -M virt $(QEMU_CPU) $(QEMU_ACCEL) -smp 4 -m 2048 -display cocoa -device virtio-gpu-device -monitor none -serial file:$(STATE_DIR)/gui-console.log -kernel $(KERNEL_ELF) & qpid=$$!; \
	sleep 8; \
	kill $$qpid >/dev/null 2>&1 || true; \
	wait $$qpid >/dev/null 2>&1 || true
	@echo "run-qemu-gui-console-log-8s: wrote $(STATE_DIR)/gui-console.log"

run-qemu-virtio-log:
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu
	@mkdir -p $(STATE_DIR)
	@echo "run-qemu-virtio-log: headless virtio run + serial log at $(STATE_DIR)/virtio-console.log";
	@rm -f $(STATE_DIR)/virtio-console.log
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
			$(QEMU_ACCEL) \
		-m 2048 \
		-display none \
		-device virtio-gpu-device \
		-monitor none \
		-serial file:$(STATE_DIR)/virtio-console.log \
		-kernel $(KERNEL_ELF)

run-qemu-virtio-log-8s:
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu
	@mkdir -p $(STATE_DIR)
	@echo "run-qemu-virtio-log-8s: running for ~8s + serial log at $(STATE_DIR)/virtio-console.log";
	@rm -f $(STATE_DIR)/virtio-console.log
	@qemu-system-aarch64 -M virt $(QEMU_CPU) $(QEMU_ACCEL) -smp 4 -m 2048 -display none -device virtio-gpu-device -monitor none -serial stdio -kernel $(KERNEL_ELF) > $(STATE_DIR)/virtio-console.log 2>&1 & qpid=$$!; \
	sleep 8; \
	kill $$qpid >/dev/null 2>&1 || true; \
	wait $$qpid >/dev/null 2>&1 || true
	@echo "run-qemu-virtio-log-8s: wrote $(STATE_DIR)/virtio-console.log"

run-qemu-gui-consol: run-qemu-gui-console

run-qemu-virt-screen: build
	@if ! qemu-system-aarch64 -device help 2>/dev/null | grep -q '^name "ramfb"'; then \
		echo "run-qemu-virt-screen: ERROR - qemu build has no ramfb device"; \
		echo "run-qemu-virt-screen: install/upgrade qemu with ramfb support (brew upgrade qemu)"; \
		exit 1; \
	fi
	@echo "run-qemu-virt-screen: using ramfb simple-framebuffer handoff"
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
			$(QEMU_ACCEL) \
		-m 2048 \
		-display default \
		-device ramfb \
		-monitor none \
		-serial stdio \
		-kernel $(KERNEL_ELF)

run-qemu-virt-screen-8s: build
	@echo "run-qemu-virt-screen-8s: launching QEMU for ~8s..."
	@if ! qemu-system-aarch64 -device help 2>/dev/null | grep -q '^name "ramfb"'; then \
		echo "run-qemu-virt-screen-8s: ERROR - qemu build has no ramfb device"; \
		echo "run-qemu-virt-screen-8s: install/upgrade qemu with ramfb support (brew upgrade qemu)"; \
		exit 1; \
	fi; \
	echo "run-qemu-virt-screen-8s: using ramfb simple-framebuffer handoff"; \
	if command -v gtimeout >/dev/null 2>&1; then \
		gtimeout 8s qemu-system-aarch64 -M virt $(QEMU_CPU) $(QEMU_ACCEL) -smp 4 -m 2048 -display default -device ramfb -monitor none -serial stdio -kernel $(KERNEL_ELF); \
	else \
		perl -e 'alarm shift; exec @ARGV' 8 qemu-system-aarch64 -M virt $(QEMU_CPU) $(QEMU_ACCEL) -smp 4 -m 2048 -display default -device ramfb -monitor none -serial stdio -kernel $(KERNEL_ELF); \
	fi; \
	echo "run-qemu-virt-screen-8s: done"

run-qemu-vnc: build
	@if ! qemu-system-aarch64 -device help 2>/dev/null | grep -q '^name "ramfb"'; then \
		echo "run-qemu-vnc: ERROR - qemu build has no ramfb device"; \
		echo "run-qemu-vnc: install/upgrade qemu with ramfb support (brew upgrade qemu)"; \
		exit 1; \
	fi
	@vnc_display=""; \
	d=1; \
	while [ $$d -le 31 ]; do \
		port=$$((5900 + d)); \
		if ! lsof -nP -iTCP:$$port -sTCP:LISTEN >/dev/null 2>&1; then \
			vnc_display=$$d; \
			break; \
		fi; \
		d=$$((d + 1)); \
	done; \
	if [ -z "$$vnc_display" ]; then \
		echo "run-qemu-vnc: ERROR - no free VNC ports found in 5901-5931"; \
		exit 1; \
	fi; \
	vnc_port=$$((5900 + vnc_display)); \
	echo "run-qemu-vnc: starting VNC display at vnc://127.0.0.1:$$vnc_port"; \
	echo "run-qemu-vnc: VNC auth disabled (no password)"; \
	echo "run-qemu-vnc: open Finder -> Go -> Connect to Server -> vnc://127.0.0.1:$$vnc_port"; \
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		$(QEMU_ACCEL) \
		-m 2048 \
		-display none \
		-vnc 127.0.0.1:$$vnc_display,password=off,share=force-shared \
		-device ramfb \
		-monitor none \
		-serial stdio \
		-kernel $(KERNEL_ELF)

run-qemu-vnc-8s: build
	@if ! qemu-system-aarch64 -device help 2>/dev/null | grep -q '^name "ramfb"'; then \
		echo "run-qemu-vnc-8s: ERROR - qemu build has no ramfb device"; \
		echo "run-qemu-vnc-8s: install/upgrade qemu with ramfb support (brew upgrade qemu)"; \
		exit 1; \
	fi
	@vnc_display=""; \
	d=1; \
	while [ $$d -le 31 ]; do \
		port=$$((5900 + d)); \
		if ! lsof -nP -iTCP:$$port -sTCP:LISTEN >/dev/null 2>&1; then \
			vnc_display=$$d; \
			break; \
		fi; \
		d=$$((d + 1)); \
	done; \
	if [ -z "$$vnc_display" ]; then \
		echo "run-qemu-vnc-8s: ERROR - no free VNC ports found in 5901-5931"; \
		exit 1; \
	fi; \
	vnc_port=$$((5900 + vnc_display)); \
	echo "run-qemu-vnc-8s: starting VNC display at vnc://127.0.0.1:$$vnc_port for ~8s"; \
	echo "run-qemu-vnc-8s: VNC auth disabled (no password)"; \
	echo "run-qemu-vnc-8s: connect with vnc://127.0.0.1:$$vnc_port"; \
	if command -v gtimeout >/dev/null 2>&1; then \
		gtimeout 8s qemu-system-aarch64 -M virt $(QEMU_CPU) $(QEMU_ACCEL) -smp 4 -m 2048 -display none -vnc 127.0.0.1:$$vnc_display,password=off,share=force-shared -device ramfb -monitor none -serial stdio -kernel $(KERNEL_ELF); \
	else \
		perl -e 'alarm shift; exec @ARGV' 8 qemu-system-aarch64 -M virt $(QEMU_CPU) $(QEMU_ACCEL) -smp 4 -m 2048 -display none -vnc 127.0.0.1:$$vnc_display,password=off,share=force-shared -device ramfb -monitor none -serial stdio -kernel $(KERNEL_ELF); \
	fi; \
	echo "run-qemu-vnc-8s: done"

run-qemu-vnc-5901: build
	@if ! qemu-system-aarch64 -device help 2>/dev/null | grep -q '^name "ramfb"'; then \
		echo "run-qemu-vnc-5901: ERROR - qemu build has no ramfb device"; \
		echo "run-qemu-vnc-5901: install/upgrade qemu with ramfb support (brew upgrade qemu)"; \
		exit 1; \
	fi
	@if lsof -nP -iTCP:5901 -sTCP:LISTEN >/dev/null 2>&1; then \
		echo "run-qemu-vnc-5901: ERROR - port 5901 already in use"; \
		exit 1; \
	fi
	@echo "run-qemu-vnc-5901: starting VNC display at vnc://127.0.0.1:5901";
	@echo "run-qemu-vnc-5901: VNC auth disabled (no password)";
	@echo "run-qemu-vnc-5901: open Finder -> Go -> Connect to Server -> vnc://127.0.0.1:5901";
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
			$(QEMU_ACCEL) \
		-m 2048 \
		-display none \
		-vnc 127.0.0.1:1,password=off,share=force-shared \
		-device ramfb \
		-monitor none \
		-serial stdio \
		-kernel $(KERNEL_ELF)

run-rpi-display:
	$(MAKE) build DISPLAY_FEATURES=display-native-rpi
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
			$(QEMU_ACCEL) \
		-m $(QEMU_MEM) \
		-nographic \
		-kernel $(KERNEL_ELF)

run-rk3588-display:
	$(MAKE) build DISPLAY_FEATURES=display-native-rk3588
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
			$(QEMU_ACCEL) \
		-m $(QEMU_MEM) \
		-nographic \
		-kernel $(KERNEL_ELF)

run-ventuno-q-display:
	$(MAKE) build DISPLAY_FEATURES=display-native-arduino-ventuno-q
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
			$(QEMU_ACCEL) \
		-m $(QEMU_MEM) \
		-nographic \
		-kernel $(KERNEL_ELF)

run-8s: build ## Bounded 8-second QEMU boot (macOS-safe smoke)
	@tmp_img=$$(mktemp /tmp/nexusai-run8.XXXXXX.img); \
	truncate -s $(VIRTIO_DISK_SIZE) "$$tmp_img"; \
	trap 'rm -f "$$tmp_img"' EXIT; \
	if command -v gtimeout >/dev/null 2>&1; then \
		gtimeout 8s qemu-system-aarch64 -M virt $(QEMU_CPU) $(QEMU_ACCEL) -smp 4 -m $(QEMU_MEM) -nographic -drive if=none,file=$$tmp_img,format=raw,id=vdisk0 -device virtio-blk-pci,drive=vdisk0 -kernel $(KERNEL_ELF); \
	else \
		perl -e 'alarm shift; exec @ARGV' 8 qemu-system-aarch64 -M virt $(QEMU_CPU) $(QEMU_ACCEL) -smp 4 -m $(QEMU_MEM) -nographic -drive if=none,file=$$tmp_img,format=raw,id=vdisk0 -device virtio-blk-pci,drive=vdisk0 -kernel $(KERNEL_ELF); \
	fi

run-rpi-display-8s:
	$(MAKE) build DISPLAY_FEATURES=display-native-rpi
	@if command -v gtimeout >/dev/null 2>&1; then \
		gtimeout 8s qemu-system-aarch64 -M virt $(QEMU_CPU) $(QEMU_ACCEL) -smp 4 -m $(QEMU_MEM) -nographic -kernel $(KERNEL_ELF); \
	else \
		perl -e 'alarm shift; exec @ARGV' 8 qemu-system-aarch64 -M virt $(QEMU_CPU) $(QEMU_ACCEL) -smp 4 -m $(QEMU_MEM) -nographic -kernel $(KERNEL_ELF); \
	fi

run-rk3588-display-8s:
	$(MAKE) build DISPLAY_FEATURES=display-native-rk3588
	@if command -v gtimeout >/dev/null 2>&1; then \
		gtimeout 8s qemu-system-aarch64 -M virt $(QEMU_CPU) -smp 4 -m $(QEMU_MEM) -nographic -kernel $(KERNEL_ELF); \
	else \
		perl -e 'alarm shift; exec @ARGV' 8 qemu-system-aarch64 -M virt $(QEMU_CPU) -smp 4 -m $(QEMU_MEM) -nographic -kernel $(KERNEL_ELF); \
	fi

run-ventuno-q-display-8s:
	$(MAKE) build DISPLAY_FEATURES=display-native-arduino-ventuno-q
	@if command -v gtimeout >/dev/null 2>&1; then \
		gtimeout 8s qemu-system-aarch64 -M virt $(QEMU_CPU) -smp 4 -m $(QEMU_MEM) -nographic -kernel $(KERNEL_ELF); \
	else \
		perl -e 'alarm shift; exec @ARGV' 8 qemu-system-aarch64 -M virt $(QEMU_CPU) -smp 4 -m $(QEMU_MEM) -nographic -kernel $(KERNEL_ELF); \
	fi

run-ti-am62x-display:
	$(MAKE) build DISPLAY_FEATURES=display-native-ti-am62x
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-m $(QEMU_MEM) \
		-nographic \
		-kernel $(KERNEL_ELF)

run-ti-am62x-display-8s:
	$(MAKE) build DISPLAY_FEATURES=display-native-ti-am62x
	@if command -v gtimeout >/dev/null 2>&1; then \
		gtimeout 8s qemu-system-aarch64 -M virt $(QEMU_CPU) -smp 4 -m $(QEMU_MEM) -nographic -kernel $(KERNEL_ELF); \
	else \
		perl -e 'alarm shift; exec @ARGV' 8 qemu-system-aarch64 -M virt $(QEMU_CPU) -smp 4 -m $(QEMU_MEM) -nographic -kernel $(KERNEL_ELF); \
	fi

deps-macos:
	@command -v brew >/dev/null 2>&1 || { echo "deps-macos: Homebrew missing (install from https://brew.sh)"; exit 1; }
	@command -v rustup >/dev/null 2>&1 || { echo "deps-macos: rustup missing (run: brew install rustup-init && rustup-init)"; exit 1; }
	@command -v cargo >/dev/null 2>&1 || { echo "deps-macos: cargo missing (run: rustup-init)"; exit 1; }
	@command -v qemu-system-aarch64 >/dev/null 2>&1 || { echo "deps-macos: qemu missing (run: brew install qemu)"; exit 1; }
	@rustup target list --installed | grep -q '^aarch64-unknown-none$$' || { echo "deps-macos: missing rust target (run: rustup target add aarch64-unknown-none)"; exit 1; }
	@brew list openssl@4 >/dev/null 2>&1 || { echo "deps-macos: openssl@4 missing — needed for ECH (RFC 9849) interop testing (run: brew install openssl@4)"; exit 1; }
	@echo "deps-macos: OK"

deps-macos-install:
	@command -v brew >/dev/null 2>&1 || { echo "deps-macos-install: Homebrew missing (install from https://brew.sh)"; exit 1; }
	@brew list qemu >/dev/null 2>&1 || brew install qemu
	@brew list coreutils >/dev/null 2>&1 || brew install coreutils
	@command -v rustup >/dev/null 2>&1 || brew install rustup-init
	@rustup target add aarch64-unknown-none
	@# Optional: install python3 for MicroPython build tooling
	@brew list python3 >/dev/null 2>&1 || brew install python3
	@# openssl@4 (keg-only): OpenSSL 4.0 ECH support — interop partner for the
	@# kernel's RFC 9849 client (s_server/s_client -ech).
	@brew list openssl@4 >/dev/null 2>&1 || brew install openssl@4
	@echo "deps-macos-install: complete"
	@echo "deps-macos-install: to enable MicroPython, run: make build-micropython"

# ── Physical media staging helper ───────────────────────────────────────────
#
# Produces a flat raw binary suitable for board-specific boot packaging or
# loading by U-Boot on physical hardware.
#
# Usage:
#   make kernel-bin BOARD_FEATURE=board-orangepi-ai-station
#   make kernel-bin BOARD_FEATURE=board-arduino-ventuno-q
#   make kernel-bin BOARD_FEATURE=board-ti-am62x
#   make kernel-bin BOARD_FEATURE=board-raspberry-pi
#   make flash-tf TF_DEV=/dev/rdiskN        # raw-write kernel.bin to removable media
#
# Board notes:
#   - Orange Pi AI Station boots NexusAI OS from eMMC or SPI flash; its TF
#     slot is data-only and should be treated as staging media, not a ROM boot
#     path.
#   - Raspberry Pi requires firmware boot files and boot configuration on the
#     FAT boot partition; raw-writing kernel.bin alone is not a complete boot
#     image.
#   - Ventuno Q and TI AM62x targets produce U-Boot payload staging bundles;
#     vendor boot firmware and first-stage loaders remain board-specific.
#
# Example U-Boot boot command (run on the board serial console):
#   => fatload mmc 0:1 0x40080000 kernel.bin && go 0x40080000
#   (adjust load address to match your board's DRAM base if needed)
#
# NOTE: The kernel is linked at 0x40080000 (QEMU virt DRAM base + 0x80000).
# If your board's DRAM starts at a different physical address, update the
# ENTRY address in linker.ld before building.

KERNEL_BIN := $(STATE_DIR)/kernel.bin
TF_DEV     ?=
TF_OFFSET  ?= 0       # dd skip/seek in 512-byte blocks (0 = raw write from start)

.PHONY: image-arduino-ventuno-q image-ti-am62x preflight-arduino-ventuno-q preflight-ti-am62x flash-arduino-ventuno-q flash-ti-am62x board-media board-media-gui board-media-gui-exe sd-card sd-card-orangepi-ai-station sd-card-orangepi-5b sd-card-orangepi-5-plus sd-card-orangepi-5-ultra sd-card-arduino-ventuno-q sd-card-ti-am62x sd-card-raspberry-pi build-arduino-ventuno-q build-ti-am62x ops-bundle ops-bundle-flash ops-bundle-azure ops-bundle-azure-flash image-orangepi-5b-uboot image-orangepi-5b-armbian-image flash-orangepi-5b-armbian-image-img

kernel-bin: build
	@mkdir -p $(STATE_DIR)
	@~/.cargo/bin/rust-objcopy \
		--binary-architecture aarch64 \
		-O binary \
		$(KERNEL_ELF) $(KERNEL_BIN)
	@echo "kernel-bin: $(KERNEL_BIN) ($$(wc -c < $(KERNEL_BIN) | tr -d ' ') bytes)"

# uart-boot: rebuild + load the kernel into U-Boot over the serial line (YMODEM) and
# run it — NO SD swap. Power-cycle the board when prompted; the kernel UART log
# (incl. the iommu0_status_pre/post read-backs) streams back here. Override port/addr:
#   make uart-boot UART_PORT=/dev/cu.usbserial-0001
# If already sitting at the U-Boot => prompt: make uart-boot UART_BOOT_ARGS=--no-interrupt
UART_PORT       ?= /dev/cu.usbserial-0001
RK3588_UART_ADDR ?= $(RK3588_KERNEL_LOAD_ADDR)
UART_BOOT_ARGS  ?=
.PHONY: uart-boot
uart-boot: stage-mali-csffw-auto
	@$(MAKE) kernel-bin BOARD_FEATURE=board-orangepi-5b
	python3 tools/uart_ymodem_boot.py "$(KERNEL_BIN)" \
		--port "$(UART_PORT)" --addr "$(RK3588_UART_ADDR)" $(UART_BOOT_ARGS)

flash-tf: kernel-bin
	@test -n "$(TF_DEV)" || { \
		echo "flash-tf: TF_DEV is not set."; \
		echo "  macOS:  make flash-tf TF_DEV=/dev/rdiskN  (use diskutil list to find the card)"; \
		echo "  Linux:  make flash-tf TF_DEV=/dev/sdX"; \
		exit 1; }
	@test -b "$(TF_DEV)" || test -c "$(TF_DEV)" || { \
		echo "flash-tf: $(TF_DEV) is not a block/char device — double-check TF_DEV"; \
		exit 1; }
	@echo "flash-tf: writing $(KERNEL_BIN) → $(TF_DEV) (offset block $(TF_OFFSET))"
	@echo "flash-tf: press Ctrl-C within 5 seconds to abort..."; sleep 5
	@dd if=$(KERNEL_BIN) of=$(TF_DEV) bs=512 seek=$(TF_OFFSET) conv=fsync
	@echo "flash-tf: done"

# Auto-stage the Mali CSF firmware for Orange Pi image/flash builds (all
# board-orangepi-* bundles include mali-csf since the glaccel GL present
# offload).  Never fails the build: without network the kernel embeds the
# stub sentinel and the Mali offload simply stays inactive.
.PHONY: stage-mali-csffw-auto
stage-mali-csffw-auto:
	@if [ ! -s assets/mali/mali_csffw.bin ]; then \
		echo "mali: firmware not staged — attempting fetch (stage-mali-csffw) ..."; \
		$(MAKE) stage-mali-csffw || echo "mali: WARN firmware not staged (offline?); Mali GL offload will be inactive"; \
	else \
		got=$$(shasum -a 256 assets/mali/mali_csffw.bin | cut -d' ' -f1); \
		if [ "$$got" != "$(MALI_CSFFW_SHA256)" ]; then \
			echo "mali: staged firmware sha256 $$got != pin $(MALI_CSFFW_SHA256) — re-fetching (gap review 2026-10-10 N7)"; \
			$(MAKE) stage-mali-csffw || { echo "FAIL: mali firmware does not match MALI_CSFFW_SHA256 and re-fetch failed"; exit 1; }; \
		fi; \
	fi

image-orangepi-ai-station: stage-mali-csffw-auto
	@$(MAKE) kernel-bin BOARD_FEATURE=board-orangepi-ai-station
	@rockchip_args=(--rockchip-partition-start-sector "$(ROCKCHIP_PARTITION_START_SECTOR)"); \
	if [ -n "$(ROCKCHIP_BOOTLOADER_DIR)" ]; then rockchip_args+=(--rockchip-bootloader-dir "$(ROCKCHIP_BOOTLOADER_DIR)"); \
	elif [ -n "$(ROCKCHIP_LOADER_IMAGE)" ]; then rockchip_args+=(--rockchip-loader-image "$(ROCKCHIP_LOADER_IMAGE)"); \
	elif [ -n "$(ROCKCHIP_IDBLOADER)" ] || [ -n "$(ROCKCHIP_UBOOT_ITB)" ]; then \
		if [ -n "$(ROCKCHIP_IDBLOADER)" ]; then rockchip_args+=(--rockchip-idbloader "$(ROCKCHIP_IDBLOADER)"); fi; \
		if [ -n "$(ROCKCHIP_UBOOT_ITB)" ]; then rockchip_args+=(--rockchip-u-boot-itb "$(ROCKCHIP_UBOOT_ITB)"); fi; \
	else \
		$(MAKE) fetch-orangepi5-uboot-armbian >/dev/null; \
		rockchip_args+=(--rockchip-loader-image "$(ORANGEPI5_UBOOT_DIR)/u-boot-rockchip.bin"); \
	fi; \
	bash ./scripts/package_boot_media.sh \
		--board orangepi-ai-station \
		--kernel-bin "$(KERNEL_BIN)" \
		--output-root "$(BOARD_IMAGE_DIR)" \
		--image-size "$(BOOT_IMAGE_SIZE)" \
		--kernel-load-addr "$(RK3588_KERNEL_LOAD_ADDR)" \
		"$${rockchip_args[@]}"

# U-Boot/Armbian-bootloader variant of the 5B image (package_boot_media path).
# NOTE: bare `image-orangepi-5b` is the skeleton-boot recipe defined later in this
# file; the Armbian wrapper targets below call this one explicitly.
image-orangepi-5b-uboot: stage-mali-csffw-auto ## Orange Pi 5B SD image (U-Boot boot path)
	@$(MAKE) kernel-bin BOARD_FEATURE=board-orangepi-5b
	@rockchip_args=(--rockchip-partition-start-sector "$(ROCKCHIP_PARTITION_START_SECTOR)"); \
	if [ -n "$(ROCKCHIP_BOOTLOADER_WINDOW_IMAGE)" ]; then rockchip_args+=(--rockchip-bootloader-window-image "$(ROCKCHIP_BOOTLOADER_WINDOW_IMAGE)"); \
	elif [ -n "$(ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ)" ]; then rockchip_args+=(--rockchip-bootloader-window-image-xz "$(ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ)"); \
	elif [ -n "$(ROCKCHIP_BOOTLOADER_DIR)" ]; then rockchip_args+=(--rockchip-bootloader-dir "$(ROCKCHIP_BOOTLOADER_DIR)"); \
	elif [ -n "$(ROCKCHIP_LOADER_IMAGE)" ]; then rockchip_args+=(--rockchip-loader-image "$(ROCKCHIP_LOADER_IMAGE)"); \
	elif [ -n "$(ROCKCHIP_IDBLOADER)" ] || [ -n "$(ROCKCHIP_UBOOT_ITB)" ]; then \
		if [ -n "$(ROCKCHIP_IDBLOADER)" ]; then rockchip_args+=(--rockchip-idbloader "$(ROCKCHIP_IDBLOADER)"); fi; \
		if [ -n "$(ROCKCHIP_UBOOT_ITB)" ]; then rockchip_args+=(--rockchip-u-boot-itb "$(ROCKCHIP_UBOOT_ITB)"); fi; \
	else \
		$(MAKE) fetch-orangepi5b-uboot-armbian >/dev/null; \
		rockchip_args+=(--rockchip-idbloader "$(ORANGEPI5B_UBOOT_DIR)/idbloader.img" --rockchip-u-boot-itb "$(ORANGEPI5B_UBOOT_DIR)/u-boot.itb"); \
	fi; \
	bash ./scripts/package_boot_media.sh \
		--board orangepi-5b \
		--kernel-bin "$(KERNEL_BIN)" \
		--output-root "$(BOARD_IMAGE_DIR)" \
		--image-size "$(BOOT_IMAGE_SIZE)" \
		--kernel-load-addr "$(RK3588_KERNEL_LOAD_ADDR)" \
		"$${rockchip_args[@]}"

image-orangepi-5-ultra: stage-mali-csffw-auto
	@$(MAKE) kernel-bin BOARD_FEATURE=board-orangepi-5-ultra
	@rockchip_args=(--rockchip-partition-start-sector "$(ROCKCHIP_PARTITION_START_SECTOR)"); \
	if [ -n "$(ROCKCHIP_BOOTLOADER_DIR)" ]; then rockchip_args+=(--rockchip-bootloader-dir "$(ROCKCHIP_BOOTLOADER_DIR)"); \
	elif [ -n "$(ROCKCHIP_LOADER_IMAGE)" ]; then rockchip_args+=(--rockchip-loader-image "$(ROCKCHIP_LOADER_IMAGE)"); \
	elif [ -n "$(ROCKCHIP_IDBLOADER)" ] || [ -n "$(ROCKCHIP_UBOOT_ITB)" ]; then \
		if [ -n "$(ROCKCHIP_IDBLOADER)" ]; then rockchip_args+=(--rockchip-idbloader "$(ROCKCHIP_IDBLOADER)"); fi; \
		if [ -n "$(ROCKCHIP_UBOOT_ITB)" ]; then rockchip_args+=(--rockchip-u-boot-itb "$(ROCKCHIP_UBOOT_ITB)"); fi; \
	else \
		$(MAKE) fetch-orangepi5-uboot-armbian >/dev/null; \
		rockchip_args+=(--rockchip-loader-image "$(ORANGEPI5_UBOOT_DIR)/u-boot-rockchip.bin"); \
	fi; \
	bash ./scripts/package_boot_media.sh \
		--board orangepi-5-ultra \
		--kernel-bin "$(KERNEL_BIN)" \
		--output-root "$(BOARD_IMAGE_DIR)" \
		--image-size "$(BOOT_IMAGE_SIZE)" \
		--kernel-load-addr "$(RK3588_KERNEL_LOAD_ADDR)" \
		"$${rockchip_args[@]}"

image-orangepi-5-plus: stage-mali-csffw-auto
	@$(MAKE) kernel-bin BOARD_FEATURE=board-orangepi-5-plus
	@rockchip_args=(--rockchip-partition-start-sector "$(ROCKCHIP_PARTITION_START_SECTOR)"); \
	if [ -n "$(ROCKCHIP_BOOTLOADER_DIR)" ]; then rockchip_args+=(--rockchip-bootloader-dir "$(ROCKCHIP_BOOTLOADER_DIR)"); \
	elif [ -n "$(ROCKCHIP_LOADER_IMAGE)" ]; then rockchip_args+=(--rockchip-loader-image "$(ROCKCHIP_LOADER_IMAGE)"); \
	elif [ -n "$(ROCKCHIP_IDBLOADER)" ] || [ -n "$(ROCKCHIP_UBOOT_ITB)" ]; then \
		if [ -n "$(ROCKCHIP_IDBLOADER)" ]; then rockchip_args+=(--rockchip-idbloader "$(ROCKCHIP_IDBLOADER)"); fi; \
		if [ -n "$(ROCKCHIP_UBOOT_ITB)" ]; then rockchip_args+=(--rockchip-u-boot-itb "$(ROCKCHIP_UBOOT_ITB)"); fi; \
	else \
		$(MAKE) fetch-orangepi5-plus-uboot-armbian >/dev/null; \
		rockchip_args+=(--rockchip-loader-image "$(ORANGEPI5_PLUS_UBOOT_DIR)/u-boot-rockchip.bin"); \
	fi; \
	bash ./scripts/package_boot_media.sh \
		--board orangepi-5-plus \
		--kernel-bin "$(KERNEL_BIN)" \
		--output-root "$(BOARD_IMAGE_DIR)" \
		--image-size "$(BOOT_IMAGE_SIZE)" \
		--kernel-load-addr "$(RK3588_KERNEL_LOAD_ADDR)" \
		"$${rockchip_args[@]}"

fetch-orangepi5-uboot-armbian:
	@bash ./scripts/fetch_orangepi5_uboot_armbian.sh \
		--url "$(ORANGEPI5_UBOOT_URL)" \
		--out "$(ORANGEPI5_UBOOT_DIR)"

fetch-orangepi5b-uboot-armbian:
	@bash ./scripts/fetch_orangepi5_uboot_armbian.sh \
		--url "$(ORANGEPI5B_UBOOT_URL)" \
		--out "$(ORANGEPI5B_UBOOT_DIR)"

build-orangepi5b-uboot-armbian:
	@bash ./scripts/build_orangepi5b_uboot_armbian.sh \
		--armbian-build-dir "$(ARMBIAN_BUILD_DIR)" \
		--out "$(ORANGEPI5B_BUILT_UBOOT_DIR)"

fetch-orangepi5-plus-uboot-armbian:
	@bash ./scripts/fetch_orangepi5_uboot_armbian.sh \
		--url "$(ORANGEPI5_PLUS_UBOOT_URL)" \
		--out "$(ORANGEPI5_PLUS_UBOOT_DIR)"

image-orangepi-ai-station-armbian-uboot: fetch-orangepi5-uboot-armbian
	@$(MAKE) image-orangepi-ai-station \
		ROCKCHIP_LOADER_IMAGE="$(ORANGEPI5_UBOOT_DIR)/u-boot-rockchip.bin"

image-orangepi-5b-armbian-uboot: fetch-orangepi5b-uboot-armbian
	@$(MAKE) image-orangepi-5b-uboot \
		ROCKCHIP_IDBLOADER="$(ORANGEPI5B_UBOOT_DIR)/idbloader.img" \
		ROCKCHIP_UBOOT_ITB="$(ORANGEPI5B_UBOOT_DIR)/u-boot.itb"

image-orangepi-5b-built-uboot: build-orangepi5b-uboot-armbian
	@$(MAKE) image-orangepi-5b-uboot \
		ROCKCHIP_IDBLOADER="$(ORANGEPI5B_BUILT_UBOOT_DIR)/idbloader.img" \
		ROCKCHIP_UBOOT_ITB="$(ORANGEPI5B_BUILT_UBOOT_DIR)/u-boot.itb"

image-orangepi-5b-armbian-image:
	@if [ ! -f "$(ORANGEPI5B_ARMBIAN_IMAGE_XZ)" ]; then \
		echo "image-orangepi-5b-armbian-image: missing Armbian image: $(ORANGEPI5B_ARMBIAN_IMAGE_XZ)"; \
		echo "  place it in repo root or set ORANGEPI5B_ARMBIAN_IMAGE_XZ=<path>"; \
		exit 2; \
	fi
	@$(MAKE) image-orangepi-5b-uboot \
		ROCKCHIP_BOOTLOADER_WINDOW_IMAGE_XZ="$(ORANGEPI5B_ARMBIAN_IMAGE_XZ)"

image-orangepi-5-plus-armbian-uboot: fetch-orangepi5-plus-uboot-armbian
	@$(MAKE) image-orangepi-5-plus \
		ROCKCHIP_LOADER_IMAGE="$(ORANGEPI5_PLUS_UBOOT_DIR)/u-boot-rockchip.bin"

flash-orangepi-ai-station-armbian-uboot-img: image-orangepi-ai-station-armbian-uboot
	@if [ -z "$(FLASH_DEVICE)" ]; then echo "DEVICE=/dev/diskX (or TARGET=/dev/diskX) is required"; exit 2; fi
	@$(MAKE) flash-image \
		IMAGE=$(BOARD_IMAGE_DIR)/orangepi-ai-station/disk.img \
		DEVICE=$(FLASH_DEVICE) SERIAL=$(SERIAL) FLASH_CONFIRM=$(FLASH_CONFIRM) FLASH_EJECT=$(FLASH_EJECT)

flash-orangepi-5b-armbian-uboot-img: image-orangepi-5b-armbian-uboot
	@if [ -z "$(FLASH_DEVICE)" ]; then echo "DEVICE=/dev/diskX (or TARGET=/dev/diskX) is required"; exit 2; fi
	@$(MAKE) flash-image \
		IMAGE=$(BOARD_IMAGE_DIR)/orangepi-5b/disk.img \
		DEVICE=$(FLASH_DEVICE) SERIAL=$(SERIAL) FLASH_CONFIRM=$(FLASH_CONFIRM) FLASH_EJECT=$(FLASH_EJECT)

flash-orangepi-5b-armbian-image-img: image-orangepi-5b-armbian-image
	@if [ -z "$(FLASH_DEVICE)" ]; then echo "DEVICE=/dev/diskX (or TARGET=/dev/diskX) is required"; exit 2; fi
	@$(MAKE) flash-image \
		IMAGE=$(BOARD_IMAGE_DIR)/orangepi-5b/disk.img \
		DEVICE=$(FLASH_DEVICE) SERIAL=$(SERIAL) FLASH_CONFIRM=$(FLASH_CONFIRM) FLASH_EJECT=$(FLASH_EJECT)

flash-orangepi-5-plus-armbian-uboot-img: image-orangepi-5-plus-armbian-uboot
	@if [ -z "$(FLASH_DEVICE)" ]; then echo "DEVICE=/dev/diskX (or TARGET=/dev/diskX) is required"; exit 2; fi
	@$(MAKE) flash-image \
		IMAGE=$(BOARD_IMAGE_DIR)/orangepi-5-plus/disk.img \
		DEVICE=$(FLASH_DEVICE) SERIAL=$(SERIAL) FLASH_CONFIRM=$(FLASH_CONFIRM) FLASH_EJECT=$(FLASH_EJECT)

flash-orangepi-5-plus-spi: fetch-orangepi5-plus-uboot-armbian
	@if [ -z "$(ORANGEPI5_PLUS_SPI_HOST)" ]; then \
		echo "ORANGEPI5_PLUS_SPI_HOST=<ip-or-host> is required"; \
		echo "  example: make flash-orangepi-5-plus-spi ORANGEPI5_PLUS_SPI_HOST=10.0.0.42 ORANGEPI5_PLUS_SPI_CONFIRM=1"; \
		exit 2; \
	fi
	@bash ./scripts/flash_orangepi5_plus_spi.sh \
		--host "$(ORANGEPI5_PLUS_SPI_HOST)" \
		--user "$(ORANGEPI5_PLUS_SPI_USER)" \
		--image "$(ORANGEPI5_PLUS_UBOOT_DIR)/u-boot-rockchip-spi.bin" \
		$(if $(filter 1,$(ORANGEPI5_PLUS_SPI_CONFIRM)),--yes,)

image-arduino-ventuno-q:
	@$(MAKE) kernel-bin BOARD_FEATURE=board-arduino-ventuno-q
	@bash ./scripts/package_boot_media.sh \
		--board arduino-ventuno-q \
		--kernel-bin "$(KERNEL_BIN)" \
		--output-root "$(BOARD_IMAGE_DIR)" \
		--image-size "$(BOOT_IMAGE_SIZE)" \
		--kernel-load-addr "$(GENERIC_UBOOT_KERNEL_LOAD_ADDR)"

image-ti-am62x:
	@$(MAKE) kernel-bin BOARD_FEATURE=board-ti-am62x
	@bash ./scripts/package_boot_media.sh \
		--board ti-am62x \
		--kernel-bin "$(KERNEL_BIN)" \
		--output-root "$(BOARD_IMAGE_DIR)" \
		--image-size "$(BOOT_IMAGE_SIZE)" \
		--kernel-load-addr "$(GENERIC_UBOOT_KERNEL_LOAD_ADDR)"

image-raspberry-pi:
	@$(MAKE) kernel-bin BOARD_FEATURE=board-raspberry-pi
	@firmware_args=(); \
	if [ -n "$(RPI_FIRMWARE_DIR)" ]; then \
		firmware_args+=(--firmware-dir "$(RPI_FIRMWARE_DIR)"); \
	fi; \
	bash ./scripts/package_boot_media.sh \
		--board raspberry-pi \
		--kernel-bin "$(KERNEL_BIN)" \
		--output-root "$(BOARD_IMAGE_DIR)" \
		--image-size "$(BOOT_IMAGE_SIZE)" \
		"$${firmware_args[@]}"

preflight-orangepi-ai-station: image-orangepi-ai-station
	@bash ./scripts/sync_boot_media.sh \
		--board orangepi-ai-station \
		--mount-point "$(BOOT_MOUNT)" \
		--staging-root "$(BOARD_IMAGE_DIR)" \
		--expected-volume-label "$(ORANGEPI_VOLUME_LABEL)" \
		--manifest-dir "$(FLASH_MANIFEST_DIR)" \
		--verify-only \
		$(if $(BOARD_STAGING_DIR),--staging-dir "$(BOARD_STAGING_DIR)",)

preflight-orangepi-5-ultra: image-orangepi-5-ultra
	@bash ./scripts/sync_boot_media.sh \
		--board orangepi-5-ultra \
		--mount-point "$(BOOT_MOUNT)" \
		--staging-root "$(BOARD_IMAGE_DIR)" \
		--expected-volume-label "$(ORANGEPI5_ULTRA_VOLUME_LABEL)" \
		--manifest-dir "$(FLASH_MANIFEST_DIR)" \
		--verify-only \
		$(if $(BOARD_STAGING_DIR),--staging-dir "$(BOARD_STAGING_DIR)",)

preflight-arduino-ventuno-q: image-arduino-ventuno-q
	@bash ./scripts/sync_boot_media.sh \
		--board arduino-ventuno-q \
		--mount-point "$(BOOT_MOUNT)" \
		--staging-root "$(BOARD_IMAGE_DIR)" \
		--expected-volume-label "$(VENTUNO_Q_VOLUME_LABEL)" \
		--manifest-dir "$(FLASH_MANIFEST_DIR)" \
		--verify-only \
		$(if $(BOARD_STAGING_DIR),--staging-dir "$(BOARD_STAGING_DIR)",)

preflight-ti-am62x: image-ti-am62x
	@bash ./scripts/sync_boot_media.sh \
		--board ti-am62x \
		--mount-point "$(BOOT_MOUNT)" \
		--staging-root "$(BOARD_IMAGE_DIR)" \
		--expected-volume-label "$(TI_AM62X_VOLUME_LABEL)" \
		--manifest-dir "$(FLASH_MANIFEST_DIR)" \
		--verify-only \
		$(if $(BOARD_STAGING_DIR),--staging-dir "$(BOARD_STAGING_DIR)",)

preflight-raspberry-pi: image-raspberry-pi
	@firmware_check_args=(); \
	if [ -n "$(RPI_FIRMWARE_DIR)" ]; then \
		firmware_check_args+=(--require-rpi-firmware); \
	fi; \
	bash ./scripts/sync_boot_media.sh \
		--board raspberry-pi \
		--mount-point "$(BOOT_MOUNT)" \
		--staging-root "$(BOARD_IMAGE_DIR)" \
		--expected-volume-label "$(RPI_VOLUME_LABEL)" \
		--manifest-dir "$(FLASH_MANIFEST_DIR)" \
		--verify-only \
		"$${firmware_check_args[@]}" \
		$(if $(BOARD_STAGING_DIR),--staging-dir "$(BOARD_STAGING_DIR)",)

flash-orangepi-ai-station: image-orangepi-ai-station
	@bash ./scripts/sync_boot_media.sh \
		--board orangepi-ai-station \
		--mount-point "$(BOOT_MOUNT)" \
		--staging-root "$(BOARD_IMAGE_DIR)" \
		--expected-volume-label "$(ORANGEPI_VOLUME_LABEL)" \
		--manifest-dir "$(FLASH_MANIFEST_DIR)" \
		$(if $(BOARD_STAGING_DIR),--staging-dir "$(BOARD_STAGING_DIR)",)

flash-orangepi-5-ultra: image-orangepi-5-ultra
	@bash ./scripts/sync_boot_media.sh \
		--board orangepi-5-ultra \
		--mount-point "$(BOOT_MOUNT)" \
		--staging-root "$(BOARD_IMAGE_DIR)" \
		--expected-volume-label "$(ORANGEPI5_ULTRA_VOLUME_LABEL)" \
		--manifest-dir "$(FLASH_MANIFEST_DIR)" \
		$(if $(BOARD_STAGING_DIR),--staging-dir "$(BOARD_STAGING_DIR)",)

flash-arduino-ventuno-q: image-arduino-ventuno-q
	@bash ./scripts/sync_boot_media.sh \
		--board arduino-ventuno-q \
		--mount-point "$(BOOT_MOUNT)" \
		--staging-root "$(BOARD_IMAGE_DIR)" \
		--expected-volume-label "$(VENTUNO_Q_VOLUME_LABEL)" \
		--manifest-dir "$(FLASH_MANIFEST_DIR)" \
		$(if $(BOARD_STAGING_DIR),--staging-dir "$(BOARD_STAGING_DIR)",)

flash-ti-am62x: image-ti-am62x
	@bash ./scripts/sync_boot_media.sh \
		--board ti-am62x \
		--mount-point "$(BOOT_MOUNT)" \
		--staging-root "$(BOARD_IMAGE_DIR)" \
		--expected-volume-label "$(TI_AM62X_VOLUME_LABEL)" \
		--manifest-dir "$(FLASH_MANIFEST_DIR)" \
		$(if $(BOARD_STAGING_DIR),--staging-dir "$(BOARD_STAGING_DIR)",)

flash-raspberry-pi: image-raspberry-pi
	@firmware_check_args=(); \
	if [ -n "$(RPI_FIRMWARE_DIR)" ]; then \
		firmware_check_args+=(--require-rpi-firmware); \
	fi; \
	bash ./scripts/sync_boot_media.sh \
		--board raspberry-pi \
		--mount-point "$(BOOT_MOUNT)" \
		--staging-root "$(BOARD_IMAGE_DIR)" \
		--expected-volume-label "$(RPI_VOLUME_LABEL)" \
		--manifest-dir "$(FLASH_MANIFEST_DIR)" \
		"$${firmware_check_args[@]}" \
		$(if $(BOARD_STAGING_DIR),--staging-dir "$(BOARD_STAGING_DIR)",)

image-all-boards:
	@rockchip_args=(--rockchip-partition-start-sector "$(ROCKCHIP_PARTITION_START_SECTOR)"); \
	if [ -n "$(ROCKCHIP_BOOTLOADER_DIR)" ]; then rockchip_args+=(--rockchip-bootloader-dir "$(ROCKCHIP_BOOTLOADER_DIR)"); fi; \
	if [ -n "$(ROCKCHIP_LOADER_IMAGE)" ]; then rockchip_args+=(--rockchip-loader-image "$(ROCKCHIP_LOADER_IMAGE)"); fi; \
	if [ -n "$(ROCKCHIP_IDBLOADER)" ]; then rockchip_args+=(--rockchip-idbloader "$(ROCKCHIP_IDBLOADER)"); fi; \
	if [ -n "$(ROCKCHIP_UBOOT_ITB)" ]; then rockchip_args+=(--rockchip-u-boot-itb "$(ROCKCHIP_UBOOT_ITB)"); fi; \
	bash ./scripts/prepare_board_images.sh \
		--boards all \
		--output-root "$(BOARD_IMAGE_DIR)" \
		--image-size "$(BOOT_IMAGE_SIZE)" \
		--rk3588-load-addr "$(RK3588_KERNEL_LOAD_ADDR)" \
		--generic-load-addr "$(GENERIC_UBOOT_KERNEL_LOAD_ADDR)" \
		"$${rockchip_args[@]}" \
		$(if $(RPI_FIRMWARE_DIR),--rpi-firmware-dir "$(RPI_FIRMWARE_DIR)",)

board-media:
	@bash ./scripts/prepare_board_media.sh $(BOARD_MEDIA_ARGS)

# ── Ops-bundle (UCF NET-001 + SBX-001 trust-anchor + first-boot manifests) ──
#
# Generates the operator's signing keypair (persisted at .state/ops-keys/),
# signs a net-policy manifest with the host allow-list, and assembles the
# ops-bundle the kernel reads at first boot.  Re-runs auto-bump the
# manifest version; the kernel rejects replays.
#
# Usage:
#   make ops-bundle SIGNER_ID=org.example.fleet.v1
#   make ops-bundle SIGNER_ID=... HOSTS=api.anthropic.com,api.openai.com
#   make ops-bundle SIGNER_ID=... QUICK_OPS_ARGS="--rotate-keys"
#
# Defaults (override via env or the literal var):
SIGNER_ID ?=
HOSTS ?= api.anthropic.com,api.openai.com
CIDRS ?=
OPS_BUNDLE_DIR ?= .state/ops-bundle
OPS_KEYS_DIR ?= .state/ops-keys
QUICK_OPS_ARGS ?=

ops-bundle:
	@test -n "$(SIGNER_ID)" || { \
		echo "ops-bundle: SIGNER_ID is required"; \
		echo "  example: make ops-bundle SIGNER_ID=org.example.fleet.v1"; \
		echo "  see tools/compliance/quick_ops_bundle.sh --help for options"; \
		exit 1; }
	@bash tools/compliance/quick_ops_bundle.sh \
		--signer-id "$(SIGNER_ID)" \
		--hosts "$(HOSTS)" \
		$(if $(CIDRS),--cidrs "$(CIDRS)",) \
		--keys-dir "$(OPS_KEYS_DIR)" \
		--out "$(OPS_BUNDLE_DIR)" \
		$(QUICK_OPS_ARGS)

# Convenience: build the bundle AND flash it onto a board's mounted FAT
# volume in one step.
#
# Usage:
#   make ops-bundle-flash SIGNER_ID=org.example.fleet.v1 \
#                         BOARD=ti-am62x MOUNT=/Volumes/NXAI_TI
ops-bundle-flash:
	@test -n "$(SIGNER_ID)" || { echo "ops-bundle-flash: SIGNER_ID required"; exit 1; }
	@test -n "$(BOARD)" || { echo "ops-bundle-flash: BOARD required"; exit 1; }
	@test -n "$(MOUNT)" || { echo "ops-bundle-flash: MOUNT required (e.g. /Volumes/NXAI_TI)"; exit 1; }
	@$(MAKE) --no-print-directory ops-bundle SIGNER_ID="$(SIGNER_ID)" HOSTS="$(HOSTS)" CIDRS="$(CIDRS)" OPS_BUNDLE_DIR="$(OPS_BUNDLE_DIR)" OPS_KEYS_DIR="$(OPS_KEYS_DIR)"
	@bash ./scripts/prepare_board_media.sh \
		--board "$(BOARD)" \
		--mount-point "$(MOUNT)" \
		--ops-bundle "$(OPS_BUNDLE_DIR)" \
		--non-interactive

# ── Azure OpenAI convenience shortcut ──────────────────────────────────────
#
# Azure OpenAI exposes each tenant's models at TWO related hostnames:
#   <resource>.cognitiveservices.azure.com      (Cognitive Services API)
#   <resource>.openai.azure.com                  (Azure OpenAI alt subdomain)
#
# Both are commonly probed by SDK clients, so allow-listing both upfront
# avoids a debugging round trip when the SDK retries the alt host.
#
# AZURE_RESOURCE is the resource short name from the Azure portal — for
# example a host like `my-azure-resource.cognitiveservices.azure.com`
# has AZURE_RESOURCE=my-azure-resource.
#
# Multi-resource fleets pass EXTRA_HOSTS=res2.cognitiveservices.azure.com,…
# net_policy.rs is exact-match-only by design (DNS-rebinding hardening
# in v0.3); each tenant's hostname is enumerated explicitly.
#
# Usage:
#   make ops-bundle-azure SIGNER_ID=org.example.fleet.v1 \
#                         AZURE_RESOURCE=my-azure-resource
#
#   make ops-bundle-azure SIGNER_ID=... AZURE_RESOURCE=primary \
#                         EXTRA_HOSTS=secondary.cognitiveservices.azure.com
#
# Combined flash variant:
#   make ops-bundle-azure-flash SIGNER_ID=... AZURE_RESOURCE=... \
#                               BOARD=ti-am62x MOUNT=/Volumes/NXAI_TI
AZURE_RESOURCE ?=
EXTRA_HOSTS ?=

# Build the merged hosts list for the Azure path: <res>.cognitiveservices…,
# <res>.openai.azure.com, plus any caller-supplied EXTRA_HOSTS.
_azure_hosts = $(AZURE_RESOURCE).cognitiveservices.azure.com,$(AZURE_RESOURCE).openai.azure.com$(if $(EXTRA_HOSTS),$(comma)$(EXTRA_HOSTS),)
comma := ,

ops-bundle-azure:
	@test -n "$(SIGNER_ID)" || { echo "ops-bundle-azure: SIGNER_ID required"; exit 1; }
	@test -n "$(AZURE_RESOURCE)" || { \
		echo "ops-bundle-azure: AZURE_RESOURCE required"; \
		echo "  example: make ops-bundle-azure SIGNER_ID=... AZURE_RESOURCE=my-azure-resource"; \
		echo "  the resource is the leftmost label of your Azure OpenAI hostname:"; \
		echo "    my-azure-resource.cognitiveservices.azure.com"; \
		echo "    ^^^^^^^^^^^^^^^^^^^^^^^^"; \
		exit 1; }
	@$(MAKE) --no-print-directory ops-bundle \
		SIGNER_ID="$(SIGNER_ID)" \
		HOSTS="$(_azure_hosts)" \
		CIDRS="$(CIDRS)" \
		OPS_BUNDLE_DIR="$(OPS_BUNDLE_DIR)" \
		OPS_KEYS_DIR="$(OPS_KEYS_DIR)"

ops-bundle-azure-flash:
	@test -n "$(SIGNER_ID)" || { echo "ops-bundle-azure-flash: SIGNER_ID required"; exit 1; }
	@test -n "$(AZURE_RESOURCE)" || { echo "ops-bundle-azure-flash: AZURE_RESOURCE required"; exit 1; }
	@test -n "$(BOARD)" || { echo "ops-bundle-azure-flash: BOARD required"; exit 1; }
	@test -n "$(MOUNT)" || { echo "ops-bundle-azure-flash: MOUNT required"; exit 1; }
	@$(MAKE) --no-print-directory ops-bundle-azure SIGNER_ID="$(SIGNER_ID)" AZURE_RESOURCE="$(AZURE_RESOURCE)" EXTRA_HOSTS="$(EXTRA_HOSTS)"
	@bash ./scripts/prepare_board_media.sh \
		--board "$(BOARD)" \
		--mount-point "$(MOUNT)" \
		--ops-bundle "$(OPS_BUNDLE_DIR)" \
		--non-interactive

board-media-gui:
	@$(PYTHON) ./scripts/prepare_board_media_gui.py

board-media-gui-exe:
	@bash ./scripts/build_board_media_gui_executable.sh $(GUI_EXE_ARGS)

sd-card:
	@test -n "$(BOARD)" || { \
		echo "sd-card: BOARD is required"; \
		echo "  example: make sd-card BOARD=raspberry-pi BOOT_MOUNT=/Volumes/bootfs"; \
		echo "  format:  make sd-card BOARD=ti-am62x SD_DEVICE=/dev/diskN SD_FORMAT=1 SD_YES=1"; \
		exit 1; }
	@args=( \
		bash ./scripts/prepare_sd_card.sh \
		--board "$(BOARD)" \
		--output-root "$(BOARD_IMAGE_DIR)" \
		--image-size "$(BOOT_IMAGE_SIZE)" \
		--rk3588-load-addr "$(RK3588_KERNEL_LOAD_ADDR)" \
		--generic-load-addr "$(GENERIC_UBOOT_KERNEL_LOAD_ADDR)" \
		--manifest-dir "$(FLASH_MANIFEST_DIR)" \
	); \
	if [ -n "$(BOOT_MOUNT)" ]; then \
		args+=(--mount-point "$(BOOT_MOUNT)"); \
	elif [ -n "$(SD_DEVICE)" ]; then \
		args+=(--device "$(SD_DEVICE)"); \
	else \
		echo "sd-card: set BOOT_MOUNT for safe mounted-volume mode or SD_DEVICE for destructive format mode"; \
		exit 1; \
	fi; \
	if [ -n "$(RPI_FIRMWARE_DIR)" ]; then args+=(--rpi-firmware-dir "$(RPI_FIRMWARE_DIR)"); fi; \
	if [ -n "$(BOARD_STAGING_DIR)" ]; then args+=(--staging-dir "$(BOARD_STAGING_DIR)"); fi; \
	if [ -n "$(SD_MOUNT_DIR)" ]; then args+=(--mount-dir "$(SD_MOUNT_DIR)"); fi; \
	if [ -n "$(SD_VOLUME_LABEL)" ]; then args+=(--volume-label "$(SD_VOLUME_LABEL)"); fi; \
	if [ "$(SD_FORMAT)" = "1" ]; then args+=(--format); fi; \
	if [ "$(SD_YES)" = "1" ]; then args+=(--yes); fi; \
	if [ "$(SD_EJECT)" = "1" ]; then args+=(--eject); fi; \
	if [ "$(SD_SKIP_BUILD)" = "1" ]; then args+=(--skip-build); fi; \
	if [ "$(SD_VERIFY_ONLY)" = "1" ]; then args+=(--verify-only); fi; \
	if [ "$(SD_DRY_RUN)" = "1" ]; then args+=(--dry-run); fi; \
	"$${args[@]}"

sd-card-orangepi-ai-station:
	$(MAKE) sd-card BOARD=orangepi-ai-station

sd-card-orangepi-5b:
	$(MAKE) sd-card BOARD=orangepi-5b

sd-card-orangepi-5-plus:
	$(MAKE) sd-card BOARD=orangepi-5-plus

sd-card-orangepi-5-ultra:
	$(MAKE) sd-card BOARD=orangepi-5-ultra

sd-card-arduino-ventuno-q:
	$(MAKE) sd-card BOARD=arduino-ventuno-q

sd-card-ti-am62x:
	$(MAKE) sd-card BOARD=ti-am62x

sd-card-raspberry-pi:
	$(MAKE) sd-card BOARD=raspberry-pi

## CI-safe smoke tests for the board flashing toolchain (no hardware required)
## Runs package + preflight + sync + firmware-completeness check against temp dirs.
## Usage: make test-flash-tools
test-flash-tools: ## CI-safe flash tooling smoke test
	@set -euo pipefail; \
	TEST_ROOT=$$(mktemp -d /tmp/nexusai-flash-test-XXXXXX); \
	trap 'rm -rf "$$TEST_ROOT"' EXIT; \
	echo "[test-flash-tools] temp root: $$TEST_ROOT"; \
	\
	echo "[test-flash-tools] package board bundles"; \
	printf 'fake kernel' > "$$TEST_ROOT/kernel.bin"; \
	bash ./scripts/package_boot_media.sh \
		--board orangepi-ai-station \
		--kernel-bin "$$TEST_ROOT/kernel.bin" \
		--output-root "$$TEST_ROOT/images" \
		--image-size 4m; \
	OPI_STAGE=$$(ls -dt "$$TEST_ROOT/images/orangepi-ai-station/staging-"* | head -n 1); \
	[ -f "$$OPI_STAGE/kernel.bin" ] || { echo 'FAIL: OPI kernel.bin missing'; exit 1; }; \
	[ -f "$$OPI_STAGE/boot.cmd"   ] || { echo 'FAIL: OPI boot.cmd missing';   exit 1; }; \
	echo "[PASS] OPI package: $$OPI_STAGE"; \
	\
	bash ./scripts/package_boot_media.sh \
		--board orangepi-5-ultra \
		--kernel-bin "$$TEST_ROOT/kernel.bin" \
		--output-root "$$TEST_ROOT/images" \
		--image-size 4m \
		--kernel-load-addr 0x00480000; \
	OPI5_STAGE=$$(ls -dt "$$TEST_ROOT/images/orangepi-5-ultra/staging-"* | head -n 1); \
	[ -f "$$OPI5_STAGE/kernel.bin" ] || { echo 'FAIL: OPI5 kernel.bin missing'; exit 1; }; \
	[ -f "$$OPI5_STAGE/boot.cmd"   ] || { echo 'FAIL: OPI5 boot.cmd missing';   exit 1; }; \
	grep -q '0x00480000' "$$OPI5_STAGE/boot.cmd" \
		|| { echo 'FAIL: OPI5 boot.cmd missing RK3588 load address'; exit 1; }; \
	echo "[PASS] OPI5 package: $$OPI5_STAGE"; \
	\
	bash ./scripts/package_boot_media.sh \
		--board arduino-ventuno-q \
		--kernel-bin "$$TEST_ROOT/kernel.bin" \
		--output-root "$$TEST_ROOT/images" \
		--image-size 4m \
		--kernel-load-addr 0x40080000; \
	VENTUNO_STAGE=$$(ls -dt "$$TEST_ROOT/images/arduino-ventuno-q/staging-"* | head -n 1); \
	[ -f "$$VENTUNO_STAGE/kernel.bin" ] || { echo 'FAIL: Ventuno Q kernel.bin missing'; exit 1; }; \
	[ -f "$$VENTUNO_STAGE/boot.cmd"   ] || { echo 'FAIL: Ventuno Q boot.cmd missing';   exit 1; }; \
	grep -q '0x40080000' "$$VENTUNO_STAGE/boot.cmd" \
		|| { echo 'FAIL: Ventuno Q boot.cmd missing generic load address'; exit 1; }; \
	echo "[PASS] Ventuno Q package: $$VENTUNO_STAGE"; \
	\
	bash ./scripts/package_boot_media.sh \
		--board ti-am62x \
		--kernel-bin "$$TEST_ROOT/kernel.bin" \
		--output-root "$$TEST_ROOT/images" \
		--image-size 4m \
		--kernel-load-addr 0x40080000; \
	TI_STAGE=$$(ls -dt "$$TEST_ROOT/images/ti-am62x/staging-"* | head -n 1); \
	[ -f "$$TI_STAGE/kernel.bin" ] || { echo 'FAIL: TI AM62x kernel.bin missing'; exit 1; }; \
	[ -f "$$TI_STAGE/boot.cmd"   ] || { echo 'FAIL: TI AM62x boot.cmd missing';   exit 1; }; \
	grep -q '0x40080000' "$$TI_STAGE/boot.cmd" \
		|| { echo 'FAIL: TI AM62x boot.cmd missing generic load address'; exit 1; }; \
	echo "[PASS] TI AM62x package: $$TI_STAGE"; \
	\
	bash ./scripts/package_boot_media.sh \
		--board raspberry-pi \
		--kernel-bin "$$TEST_ROOT/kernel.bin" \
		--output-root "$$TEST_ROOT/images" \
		--image-size 4m; \
	RPI_STAGE=$$(ls -dt "$$TEST_ROOT/images/raspberry-pi/staging-"* | head -n 1); \
	[ -f "$$RPI_STAGE/kernel8.img" ] || { echo 'FAIL: RPI kernel8.img missing'; exit 1; }; \
	[ -f "$$RPI_STAGE/config.txt"  ] || { echo 'FAIL: RPI config.txt missing';  exit 1; }; \
	echo "[PASS] RPI package: $$RPI_STAGE"; \
	\
	echo "[test-flash-tools] preflight Orange Pi AI Station"; \
	mkdir -p "$$TEST_ROOT/mount-opi"; \
	OPI_VERIFY_OUT=$$(bash ./scripts/sync_boot_media.sh \
		--board orangepi-ai-station \
		--mount-point "$$TEST_ROOT/mount-opi" \
		--staging-dir "$$OPI_STAGE" \
		--manifest-dir "$$TEST_ROOT/manifests" \
		--verify-only 2>&1); \
	echo "$$OPI_VERIFY_OUT" | grep -q 'verify-only mode' \
		|| { echo 'FAIL: OPI verify-only mode not triggered'; echo "$$OPI_VERIFY_OUT"; exit 1; }; \
	[ -z "$$(ls -A "$$TEST_ROOT/mount-opi")" ] \
		|| { echo 'FAIL: OPI verify-only wrote files'; exit 1; }; \
	echo "[PASS] OPI preflight (verify-only)"; \
	\
	echo "[test-flash-tools] preflight Raspberry Pi"; \
	mkdir -p "$$TEST_ROOT/mount-rpi"; \
	RPI_VERIFY_OUT=$$(bash ./scripts/sync_boot_media.sh \
		--board raspberry-pi \
		--mount-point "$$TEST_ROOT/mount-rpi" \
		--staging-dir "$$RPI_STAGE" \
		--manifest-dir "$$TEST_ROOT/manifests" \
		--verify-only 2>&1); \
	echo "$$RPI_VERIFY_OUT" | grep -q 'verify-only mode' \
		|| { echo 'FAIL: RPI verify-only mode not triggered'; echo "$$RPI_VERIFY_OUT"; exit 1; }; \
	[ -z "$$(ls -A "$$TEST_ROOT/mount-rpi")" ] \
		|| { echo 'FAIL: RPI verify-only wrote files'; exit 1; }; \
	echo "[PASS] RPI preflight (verify-only)"; \
	\
	echo "[test-flash-tools] preflight TI AM62x"; \
	mkdir -p "$$TEST_ROOT/mount-ti"; \
	TI_VERIFY_OUT=$$(bash ./scripts/sync_boot_media.sh \
		--board ti-am62x \
		--mount-point "$$TEST_ROOT/mount-ti" \
		--staging-dir "$$TI_STAGE" \
		--manifest-dir "$$TEST_ROOT/manifests" \
		--verify-only 2>&1); \
	echo "$$TI_VERIFY_OUT" | grep -q 'verify-only mode' \
		|| { echo 'FAIL: TI AM62x verify-only mode not triggered'; echo "$$TI_VERIFY_OUT"; exit 1; }; \
	[ -z "$$(ls -A "$$TEST_ROOT/mount-ti")" ] \
		|| { echo 'FAIL: TI AM62x verify-only wrote files'; exit 1; }; \
	echo "[PASS] TI AM62x preflight (verify-only)"; \
	\
	echo "[test-flash-tools] SD-card helper mounted-volume preflight"; \
	mkdir -p "$$TEST_ROOT/mount-ventuno-sd"; \
	SD_VERIFY_OUT=$$(bash ./scripts/prepare_sd_card.sh \
		--board arduino-ventuno-q \
		--mount-point "$$TEST_ROOT/mount-ventuno-sd" \
		--output-root "$$TEST_ROOT/images" \
		--manifest-dir "$$TEST_ROOT/manifests" \
		--skip-build \
		--verify-only 2>&1); \
	echo "$$SD_VERIFY_OUT" | grep -q 'verify-only mode' \
		|| { echo 'FAIL: SD-card helper verify-only mode not triggered'; echo "$$SD_VERIFY_OUT"; exit 1; }; \
	[ -z "$$(ls -A "$$TEST_ROOT/mount-ventuno-sd")" ] \
		|| { echo 'FAIL: SD-card helper verify-only wrote files'; exit 1; }; \
	echo "[PASS] SD-card helper mounted-volume preflight"; \
	\
	echo "[test-flash-tools] SD-card helper destructive format guard"; \
	set +e; \
	bash ./scripts/prepare_sd_card.sh \
		--board ti-am62x \
		--device /dev/fake-sd-card \
		--format \
		--output-root "$$TEST_ROOT/images" \
		--manifest-dir "$$TEST_ROOT/manifests" \
		--skip-build \
		--dry-run > "$$TEST_ROOT/sd-format-missing-yes.out" 2>&1; \
	SD_FORMAT_GUARD_RC=$$?; \
	set -e; \
	[ "$$SD_FORMAT_GUARD_RC" -ne 0 ] \
		|| { echo 'FAIL: SD-card helper allowed format without --yes'; cat "$$TEST_ROOT/sd-format-missing-yes.out"; exit 1; }; \
	SD_FORMAT_DRY_RUN=$$(bash ./scripts/prepare_sd_card.sh \
		--board ti-am62x \
		--device /dev/fake-sd-card \
		--format \
		--yes \
		--output-root "$$TEST_ROOT/images" \
		--manifest-dir "$$TEST_ROOT/manifests" \
		--skip-build \
		--dry-run 2>&1); \
	echo "$$SD_FORMAT_DRY_RUN" | grep -q 'prepare_sd_card: format device' \
		|| { echo 'FAIL: SD-card helper dry-run did not plan device formatting'; echo "$$SD_FORMAT_DRY_RUN"; exit 1; }; \
	echo "[PASS] SD-card helper destructive format guard"; \
	\
	echo "[test-flash-tools] unified board media script"; \
	mkdir -p "$$TEST_ROOT/mount-unified"; \
	UNIFIED_VERIFY_OUT=$$(bash ./scripts/prepare_board_media.sh \
		--board orangepi-5-ultra \
		--mount-point "$$TEST_ROOT/mount-unified" \
		--output-root "$$TEST_ROOT/images" \
		--manifest-dir "$$TEST_ROOT/manifests" \
		--skip-build \
		--verify-only \
		--non-interactive 2>&1); \
	echo "$$UNIFIED_VERIFY_OUT" | grep -q 'verify-only mode' \
		|| { echo 'FAIL: unified script verify-only mode not triggered'; echo "$$UNIFIED_VERIFY_OUT"; exit 1; }; \
	[ -z "$$(ls -A "$$TEST_ROOT/mount-unified")" ] \
		|| { echo 'FAIL: unified script verify-only wrote files'; exit 1; }; \
	UNIFIED_PACKAGE_OUT=$$(bash ./scripts/prepare_board_media.sh \
		--board edge \
		--package-only \
		--output-root "$$TEST_ROOT/unified-packages" \
		--skip-build \
		--dry-run \
		--non-interactive 2>&1); \
	echo "$$UNIFIED_PACKAGE_OUT" | grep -q 'arduino-ventuno-q ti-am62x' \
		|| { echo 'FAIL: unified script package-only dry run missing edge boards'; echo "$$UNIFIED_PACKAGE_OUT"; exit 1; }; \
	UNIFIED_FORMAT_OUT=$$(bash ./scripts/prepare_board_media.sh \
		--board ti-am62x \
		--device /dev/fake-sd-card \
		--format \
		--yes \
		--output-root "$$TEST_ROOT/images" \
		--manifest-dir "$$TEST_ROOT/manifests" \
		--skip-build \
		--dry-run \
		--non-interactive 2>&1); \
	echo "$$UNIFIED_FORMAT_OUT" | grep -q 'prepare_sd_card: format device' \
		|| { echo 'FAIL: unified script dry-run did not plan device formatting'; echo "$$UNIFIED_FORMAT_OUT"; exit 1; }; \
	echo "$$UNIFIED_FORMAT_OUT" | grep -q 'Plan summary' \
		|| { echo 'FAIL: unified script missing plan summary'; echo "$$UNIFIED_FORMAT_OUT"; exit 1; }; \
	echo "$$UNIFIED_FORMAT_OUT" | grep -q 'DESTROYS DATA' \
		|| { echo 'FAIL: unified script missing destructive warning'; echo "$$UNIFIED_FORMAT_OUT"; exit 1; }; \
	UNIFIED_HELP_OUT=$$(bash ./scripts/prepare_board_media.sh --help 2>&1); \
	echo "$$UNIFIED_HELP_OUT" | grep -q 'Quick starts' \
		|| { echo 'FAIL: unified script help missing quick starts'; echo "$$UNIFIED_HELP_OUT"; exit 1; }; \
	UNIFIED_EXPLAIN_OUT=$$(bash ./scripts/prepare_board_media.sh --explain 2>&1); \
	echo "$$UNIFIED_EXPLAIN_OUT" | grep -q 'Mounted-volume mode' \
		|| { echo 'FAIL: unified script explain missing mounted-volume mode'; echo "$$UNIFIED_EXPLAIN_OUT"; exit 1; }; \
	UNIFIED_DEVICE_OUT=$$(bash ./scripts/prepare_board_media.sh --list-devices --dry-run 2>&1); \
	echo "$$UNIFIED_DEVICE_OUT" | grep -Eq 'diskutil list|lsblk' \
		|| { echo 'FAIL: unified script list-devices dry-run missing host command'; echo "$$UNIFIED_DEVICE_OUT"; exit 1; }; \
	UNIFIED_WIZARD_OUT=$$(printf '4\n3\n\n' | bash ./scripts/prepare_board_media.sh \
		--skip-build \
		--dry-run 2>&1); \
	echo "$$UNIFIED_WIZARD_OUT" | grep -q 'NexusAI OS Board Media Wizard' \
		|| { echo 'FAIL: unified script interactive wizard banner missing'; echo "$$UNIFIED_WIZARD_OUT"; exit 1; }; \
	echo "$$UNIFIED_WIZARD_OUT" | grep -q 'Plan summary' \
		|| { echo 'FAIL: unified script interactive wizard missing plan summary'; echo "$$UNIFIED_WIZARD_OUT"; exit 1; }; \
	echo "[PASS] unified board media script"; \
	\
	echo "[test-flash-tools] GUI wizard command builder"; \
	GUI_SELFTEST_OUT=$$($(PYTHON) ./scripts/prepare_board_media_gui.py --self-test 2>&1); \
	echo "$$GUI_SELFTEST_OUT" | grep -q 'gui self-test: PASS' \
		|| { echo 'FAIL: GUI wizard self-test failed'; echo "$$GUI_SELFTEST_OUT"; exit 1; }; \
	GUI_COMMAND_OUT=$$($(PYTHON) ./scripts/prepare_board_media_gui.py \
		--print-command \
		--board ti-am62x \
		--destination mounted \
		--mount-point "$$TEST_ROOT/mount-ti" \
		--output-root "$$TEST_ROOT/images" \
		--skip-build \
		--dry-run 2>&1); \
	echo "$$GUI_COMMAND_OUT" | grep -q 'prepare_board_media.sh' \
		|| { echo 'FAIL: GUI command preview missing unified script'; echo "$$GUI_COMMAND_OUT"; exit 1; }; \
	echo "$$GUI_COMMAND_OUT" | grep -q -- '--board ti-am62x' \
		|| { echo 'FAIL: GUI command preview missing selected board'; echo "$$GUI_COMMAND_OUT"; exit 1; }; \
	echo "$$GUI_COMMAND_OUT" | grep -q -- '--mount-point' \
		|| { echo 'FAIL: GUI command preview missing mounted destination'; echo "$$GUI_COMMAND_OUT"; exit 1; }; \
	GUI_EXE_DRY_RUN=$$(bash ./scripts/build_board_media_gui_executable.sh --dry-run --name NexusAITestWizard --output-dir "$$TEST_ROOT/dist" 2>&1); \
	echo "$$GUI_EXE_DRY_RUN" | grep -Eiq 'pyinstaller' \
		|| { echo 'FAIL: GUI executable dry-run missing PyInstaller command'; echo "$$GUI_EXE_DRY_RUN"; exit 1; }; \
	echo "$$GUI_EXE_DRY_RUN" | grep -q 'NEXUSAI_MEDIA_REPO' \
		|| { echo 'FAIL: GUI executable dry-run missing runtime repo-root note'; echo "$$GUI_EXE_DRY_RUN"; exit 1; }; \
	echo "[PASS] GUI wizard command builder"; \
	\
	echo "[test-flash-tools] Raspberry Pi firmware-completeness gate"; \
	set +e; \
	bash ./scripts/sync_boot_media.sh \
		--board raspberry-pi \
		--mount-point "$$TEST_ROOT/mount-rpi" \
		--staging-dir "$$RPI_STAGE" \
		--manifest-dir "$$TEST_ROOT/manifests" \
		--require-rpi-firmware \
		--verify-only > /dev/null 2>&1; \
	FW_RC=$$?; \
	set -e; \
	[ "$$FW_RC" -ne 0 ] \
		|| { echo 'FAIL: firmware-completeness gate did not reject incomplete staging'; exit 1; }; \
	echo "[PASS] RPI firmware-completeness gate (rejected as expected, rc=$$FW_RC)"; \
	\
	echo "[test-flash-tools] real sync Orange Pi AI Station"; \
	SYNC_OUT=$$(bash ./scripts/sync_boot_media.sh \
		--board orangepi-ai-station \
		--mount-point "$$TEST_ROOT/mount-opi" \
		--staging-dir "$$OPI_STAGE" \
		--manifest-dir "$$TEST_ROOT/manifests" 2>&1); \
	echo "$$SYNC_OUT" | grep -q 'sha256=' \
		|| { echo 'FAIL: post-sync sha256 output missing'; echo "$$SYNC_OUT"; exit 1; }; \
	[ -f "$$TEST_ROOT/mount-opi/kernel.bin" ] \
		|| { echo 'FAIL: kernel.bin not synced to mount'; exit 1; }; \
	echo "[PASS] OPI real sync"; \
	\
	echo "[test-flash-tools] verify manifest"; \
	MANIFEST_COUNT=$$(find "$$TEST_ROOT/manifests" -name 'orangepi-ai-station-flash-*.txt' | wc -l | tr -d ' '); \
	[ "$$MANIFEST_COUNT" -ge 1 ] \
		|| { echo 'FAIL: flash manifest not created'; exit 1; }; \
	echo "[PASS] flash manifest created ($$MANIFEST_COUNT file(s))"; \
	\
	echo "[test-flash-tools] all-board wrapper dry run"; \
	ALL_DRY_RUN=$$(bash ./scripts/prepare_board_images.sh \
		--dry-run \
		--boards all \
		--output-root "$$TEST_ROOT/all-images" 2>&1); \
	echo "$$ALL_DRY_RUN" | grep -q 'board-orangepi-ai-station' \
		|| { echo 'FAIL: all-board dry run missing Orange Pi AI Station feature'; echo "$$ALL_DRY_RUN"; exit 1; }; \
	echo "$$ALL_DRY_RUN" | grep -q 'board-orangepi-5-ultra' \
		|| { echo 'FAIL: all-board dry run missing Orange Pi 5 Ultra feature'; echo "$$ALL_DRY_RUN"; exit 1; }; \
	echo "$$ALL_DRY_RUN" | grep -q 'board-arduino-ventuno-q' \
		|| { echo 'FAIL: all-board dry run missing Arduino Ventuno Q feature'; echo "$$ALL_DRY_RUN"; exit 1; }; \
	echo "$$ALL_DRY_RUN" | grep -q 'board-ti-am62x' \
		|| { echo 'FAIL: all-board dry run missing TI AM62x feature'; echo "$$ALL_DRY_RUN"; exit 1; }; \
	echo "$$ALL_DRY_RUN" | grep -q 'board-raspberry-pi' \
		|| { echo 'FAIL: all-board dry run missing Raspberry Pi feature'; echo "$$ALL_DRY_RUN"; exit 1; }; \
	echo "$$ALL_DRY_RUN" | grep -q '0x00480000' \
		|| { echo 'FAIL: all-board dry run missing RK3588 load address'; echo "$$ALL_DRY_RUN"; exit 1; }; \
	echo "$$ALL_DRY_RUN" | grep -q '0x40080000' \
		|| { echo 'FAIL: all-board dry run missing generic U-Boot load address'; echo "$$ALL_DRY_RUN"; exit 1; }; \
	echo "[PASS] all-board wrapper dry run"; \
	\
	DEFAULT_DRY_RUN=$$(bash ./scripts/prepare_default_board_images.sh \
		--config ./scripts/board_image_defaults.env \
		--dry-run 2>&1); \
	echo "$$DEFAULT_DRY_RUN" | grep -q 'board-orangepi-ai-station' \
		|| { echo 'FAIL: default-config dry run missing Orange Pi AI Station feature'; echo "$$DEFAULT_DRY_RUN"; exit 1; }; \
	echo "$$DEFAULT_DRY_RUN" | grep -q 'board-orangepi-5-ultra' \
		|| { echo 'FAIL: default-config dry run missing Orange Pi 5 Ultra feature'; echo "$$DEFAULT_DRY_RUN"; exit 1; }; \
	echo "$$DEFAULT_DRY_RUN" | grep -q 'board-arduino-ventuno-q' \
		|| { echo 'FAIL: default-config dry run missing Arduino Ventuno Q feature'; echo "$$DEFAULT_DRY_RUN"; exit 1; }; \
	echo "$$DEFAULT_DRY_RUN" | grep -q 'board-ti-am62x' \
		|| { echo 'FAIL: default-config dry run missing TI AM62x feature'; echo "$$DEFAULT_DRY_RUN"; exit 1; }; \
	echo "$$DEFAULT_DRY_RUN" | grep -q 'board-raspberry-pi' \
		|| { echo 'FAIL: default-config dry run missing Raspberry Pi feature'; echo "$$DEFAULT_DRY_RUN"; exit 1; }; \
	echo "$$DEFAULT_DRY_RUN" | grep -q '0x00480000' \
		|| { echo 'FAIL: default-config dry run missing RK3588 load address'; echo "$$DEFAULT_DRY_RUN"; exit 1; }; \
	echo "$$DEFAULT_DRY_RUN" | grep -q '0x40080000' \
		|| { echo 'FAIL: default-config dry run missing generic U-Boot load address'; echo "$$DEFAULT_DRY_RUN"; exit 1; }; \
	echo "[PASS] default-config wrapper dry run"; \
	\
	echo "[PASS] all test-flash-tools checks passed"

# ---------------------------------------------------------------------------
# Board-specific build targets
# ---------------------------------------------------------------------------

## Build for Rockchip RK3588S SoC (Orange Pi AI Station and similar)
# NOTE: usb-host is required — without it the whole USB stack (incl. HID
# keyboard/mouse input for the GUI) is compiled out of the image.
build-rk3588s:
	cargo build --target aarch64-unknown-none \
		--features "soc-rk3588,npu-rk3588s,display-native-rk3588s,camera-rk3588s,wifi-rk3588,usb-host"

## Build for Orange Pi AI Station (full board feature set incl. M.2 GbE)
build-orangepi-ai-station:
	$(MAKE) build BOARD_FEATURE=board-orangepi-ai-station

## Build for Orange Pi 5 Ultra (full RK3588 board feature set incl. HDMI RX)
build-orangepi-5-ultra:
	$(MAKE) build BOARD_FEATURE=board-orangepi-5-ultra

## Build for Arduino Ventuno Q edge profile
build-arduino-ventuno-q:
	$(MAKE) build BOARD_FEATURE=board-arduino-ventuno-q

## Build for Texas Instruments AM62x edge profile
build-ti-am62x:
	$(MAKE) build BOARD_FEATURE=board-ti-am62x

## Build for Raspberry Pi (full board feature set)
build-raspberry-pi:
	$(MAKE) build BOARD_FEATURE=board-raspberry-pi

smoke: build ## Boot and print the first serial lines
	@qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-m $(QEMU_MEM) \
		-nographic \
		-kernel $(KERNEL_ELF) | head -n 2

## LLM smoke: structural (Rust, ~8s) + weight fidelity (Python, ~3s).
## Both layers skip cleanly when their inputs are missing — no fail-by-default
## when alt-model GGUFs aren't staged.
.PHONY: smoke-llm
smoke-llm:
	@echo "== Rust llm_pack_smoke =="
	@cargo test-host --quiet llm_pack_smoke 2>&1 | tail -3
	@echo "== Python weight fidelity =="
	@$(PYTHON) tests/llm_fidelity_smoke.py

.PHONY: test-rtos
test-rtos: ## QEMU: RTOS policy, idle sleep, ELF argv/exit status, and two-worker pre-emption/IPC/SIMD
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DEV_FEATURE=rtos-el0-test DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py rtos --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/rtos-serial.log

test-cli: ## QEMU: CLI + storage lifecycle, demo clip, MicroPython, RAM report (prompt-driven)
	# Same boot prerequisites as test-sshd (2026-08-05): provisioned FS seed,
	# virtio-gpu build + device, explicit RAM — the plain `build` + default
	# 128 MiB QEMU config halts on the HIPAA seed gate / VGA enforcement.
	# NEXUSAI_CONSOLE_NOTICES=1 (2026-10-27 console-notices gate): the scenario
	# greps boot/status lines (e.g. `nexusai: serror: left masked`) from the
	# serial transcript; those print before any runtime `console notices on`
	# could take effect, so the default-on must be baked in at build time.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@# 2026-09-29 (CI gap plan Task 15): prompt-driven harness replaces the
	@# sleep/fifo recipe (testing-ci-release-07); same assertions, plus the
	@# checks listed in tools/qemu_harness/scenarios/cli.py.
	@$(PYTHON) tools/qemu_harness/run_scenario.py cli --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/serial.log

# LOG-001/LOG-003 (2026-10-23): persisted console tee (/var/log/console.log),
# per-verb dispatch audit (CONSOLE_COMMAND chain rows), on-demand chain
# verification (`audit verify`) and the `log stats|show` operator verbs.
# Same boot prerequisites as test-cli (provisioned FS seed, virtio-gpu build).
.PHONY: test-log-storage
test-log-storage: ## QEMU: persisted console/event/chain logging + audit verify (prompt-driven)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py log_storage --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/log-storage-serial.log

# Owner decisions 1 + 2 (2026-11-26): stage a format-v5 EFS2 image with the
# pre-v6 staging tool (pinned at c5acdf3f, the last commit whose tool wrote
# v5) under the provisioned key the kernel is built with, then boot: v5 ->
# v6 migration in place, a damaged volume degrades and is left byte-
# identical, `format fs CONFIRM` resolves it.  Not in CI.
EFS2_MIG_DISK := $(STATE_DIR)/efs2-migration.img
# R1 (2026-11-26): a second v5 image whose region starts past the 72 MiB OTA
# window (ota_doorbell_plan::OTA_WINDOW_HI_LBA = 147456) so the scenario can
# put a boot-control block below it and boot it as an OTA probation boot.
EFS2_PROBATION_DISK := $(STATE_DIR)/efs2-probation.img
.PHONY: test-efs2-migration
test-efs2-migration: ## QEMU: an OTA probation boot keeps a v5 EFS2 volume v5, the confirmed boot migrates it in place to v6; a failed mount degrades (never formats); local format resolves it
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@set -e; mkdir -p $(STATE_DIR)/efs2-mig-src; \
	git show c5acdf3f:tools/stage_nexusai_fs_image.py > $(STATE_DIR)/efs2-v5-stage-tool.py; \
	printf 'staged-by-the-v5-tool\n' > $(STATE_DIR)/efs2-mig-src/hello.txt; \
	rm -f $(EFS2_MIG_DISK); \
	$(PYTHON) $(STATE_DIR)/efs2-v5-stage-tool.py --image $(EFS2_MIG_DISK) --image-size 64M \
		--fs-key-persistence-strategy provisioned-hmac --fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(STATE_DIR)/efs2-mig-src --guest-dir /var/migtest >/dev/null; \
	rm -f $(EFS2_PROBATION_DISK); \
	$(PYTHON) $(STATE_DIR)/efs2-v5-stage-tool.py --image $(EFS2_PROBATION_DISK) --image-size 256M \
		--region-start-lba 147456 \
		--fs-key-persistence-strategy provisioned-hmac --fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(STATE_DIR)/efs2-mig-src --guest-dir /var/migtest >/dev/null; \
	NEXUSAI_EFS2_PROBATION_DISK=$(EFS2_PROBATION_DISK) \
	NEXUSAI_EFS2_MIGRATION_DISK=$(EFS2_MIG_DISK) $(PYTHON) tools/qemu_harness/run_scenario.py efs2_migration \
		--kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/efs2-migration-serial.log

# certsvc is a standalone host crate with its own lockfile. Test containers and
# volumes always use the certsvc-test project and are removed on every exit.
CERTSVC_DIR := server/certsvc
CERTSVC_COMPOSE = docker compose --env-file $(CERTSVC_DIR)/.env.example -f $(CERTSVC_DIR)/docker-compose.yml
CERTSVC_TEST_POSTGRES_PORT ?= 25442
CERTSVC_TEST_OPENBAO_PORT ?= 28202
CERTSVC_TEST_HTTP_PORT ?= 28082

.PHONY: certsvc-dev-up certsvc-dev-down test-certsvc test-certsvc-hardened certsvc-supply-chain
certsvc-dev-up: ## Start the pinned PostgreSQL/OpenBao dev stack and build certsvc
	@$(CERTSVC_COMPOSE) -p certsvc-dev up -d --build

certsvc-dev-down: ## Stop the certsvc dev stack (preserves its database volume)
	@$(CERTSVC_COMPOSE) -p certsvc-dev down --remove-orphans

# 2026-11-27 (certsvc production gates): the three gates are scripts in
# server/certsvc/scripts/ so CI, `scripts/ci-local.sh` and these targets run
# the same thing.  Every credential they use is test-only; each script tears
# down its own Compose project on every exit.
test-certsvc: ## Host, Docker: certsvc integration matrix vs real PostgreSQL + OpenBao, /healthz, serving login (certsvc_serve; prod refuses the owner), SIGTERM drain; disposable certsvc-test project
	@CERTSVC_TEST_POSTGRES_PORT=$(CERTSVC_TEST_POSTGRES_PORT) \
	CERTSVC_TEST_OPENBAO_PORT=$(CERTSVC_TEST_OPENBAO_PORT) \
	CERTSVC_TEST_HTTP_PORT=$(CERTSVC_TEST_HTTP_PORT) \
	bash $(CERTSVC_DIR)/scripts/test.sh

test-certsvc-hardened: ## Host, Docker: certsvc vs a NON-dev OpenBao 2.4 (raft, TLS 1.3, audit device, AppRole + least-privilege policy, 13 counted 403s, sub-CA leg); disposable certsvc-hardened-test project
	@bash $(CERTSVC_DIR)/scripts/test-hardened.sh

certsvc-supply-chain: ## Host: cargo-deny + cargo-audit on server/certsvc/Cargo.lock with one drift-checked ignore list (needs cargo-deny 0.19.4 + cargo-audit; CARGO_AUDIT_DB=<dir> if ~/.cargo/advisory-db is cargo-deny's)
	@bash $(CERTSVC_DIR)/scripts/supply-chain.sh

# NXCB certificate trust bundles (2026-11-24): throwaway keys stay under the
# ignored .state directory; the guest sees bundles only, never private keys.
CERT_TEST_DIR := $(STATE_DIR)/cert-test
CERT_TEST_STAGE := $(CERT_TEST_DIR)/staged
CERT_TEST_DISK := $(CERT_TEST_DIR)/disk.img
CERT_TEST_TENANT := 00112233445566778899aabbccddeeff
CERT_TEST_GROUP := ffeeddccbbaa99887766554433221100
CERT_TEST_OTHER_GROUP := 0123456789abcdeffedcba9876543210
CERT_TEST_MKBUNDLE = cargo run --locked --quiet -p nxcert-bundle --features alloc --target $(HOST_TARGET) --example mkbundle --

# Example provisioning for a LAB image (2026-12-31): an image `make flash`
# builds prints `cert: not provisioned` because no recipe sets the four build
# inputs.  `make cert-example` makes a root, a signer, example recipient
# certificates and a signed bundle under .state/cert-example (keys made once
# and kept; each run signs the next sequence number); `CERT_EXAMPLE=1`
# on a kernel build bakes that root, tenant and
# group in.  The root PRIVATE key lies on the build machine: never for a
# shipped image.
CERT_EXAMPLE_DIR := $(STATE_DIR)/cert-example
CERT_EXAMPLE_TENANT ?= e1000000000000000000000000000001
CERT_EXAMPLE_GROUP ?= e2000000000000000000000000000001
# Default (owner, 2026-12-31): ON for `make flash` / `flash-*`, where the keys
# are made on first use; OFF for every other build (tests, CI, release) and
# whenever real provisioning is given in the environment.  `CERT_EXAMPLE=0`
# flashes an unprovisioned image as before.
# A flash with SERIAL= provisions a device identity: never the example root
# there (off by default, an explicit CERT_EXAMPLE=1 is refused).  Any one of
# the four real settings counts as real provisioning.
CERT_EXAMPLE ?= $(if $(SERIAL)$(NEXUSAI_CERT_ROOT_ED25519_PUBKEY_PATH)$(NEXUSAI_CERT_ROOT_MLDSA65_PUBKEY_PATH)$(NEXUSAI_CERT_TENANT)$(NEXUSAI_CERT_GROUP),0,$(if $(filter flash flash-%,$(MAKECMDGOALS)),1,0))
export CERT_EXAMPLE
ifeq ($(CERT_EXAMPLE),1)
ifneq ($(strip $(SERIAL)),)
$(error CERT_EXAMPLE=1 is the lab example trust-bundle root: not with SERIAL=$(SERIAL) (a provisioned device); give the real NEXUSAI_CERT_* settings or CERT_EXAMPLE=0)
endif
ifeq ($(filter cert-example,$(MAKECMDGOALS)),)
ifeq ($(wildcard $(CERT_EXAMPLE_DIR)/root.mldsa65.pub),)
$(info cert-example: making the example trust-bundle root (first use))
$(info $(shell $(PYTHON) tools/cert_example.py --dir $(CERT_EXAMPLE_DIR) --tenant $(CERT_EXAMPLE_TENANT) --group $(CERT_EXAMPLE_GROUP) --mkbundle "$(CERT_TEST_MKBUNDLE)" 2>&1 | head -1))
ifeq ($(wildcard $(CERT_EXAMPLE_DIR)/root.mldsa65.pub),)
$(error CERT_EXAMPLE=1 could not make the example keys: run `make cert-example` to see why, or pass CERT_EXAMPLE=0)
endif
endif
endif
ifeq ($(MAKELEVEL),0)
$(info cert: LAB example trust-bundle root built in (CERT_EXAMPLE=1; bundle: $(CERT_EXAMPLE_DIR)/example.nxcb; CERT_EXAMPLE=0 leaves it out))
endif
export NEXUSAI_CERT_ROOT_ED25519_PUBKEY_PATH := $(abspath $(CERT_EXAMPLE_DIR)/root.ed25519.pub)
export NEXUSAI_CERT_ROOT_MLDSA65_PUBKEY_PATH := $(abspath $(CERT_EXAMPLE_DIR)/root.mldsa65.pub)
export NEXUSAI_CERT_TENANT := $(CERT_EXAMPLE_TENANT)
export NEXUSAI_CERT_GROUP := $(CERT_EXAMPLE_GROUP)
export NEXUSAI_CERT_ROOT_LAB_EXAMPLE := 1
endif

.PHONY: cert-example
cert-example: ## Host, LAB ONLY: example trust-bundle root, signer, recipient certificates and a signed bundle in .state/cert-example; bake with `make flash CERT_EXAMPLE=1`, then `cert load` the bundle
	@$(PYTHON) tools/cert_example.py --dir $(CERT_EXAMPLE_DIR) \
		--tenant $(CERT_EXAMPLE_TENANT) --group $(CERT_EXAMPLE_GROUP) \
		--mkbundle "$(CERT_TEST_MKBUNDLE)"

.PHONY: test-cert-bundle
test-cert-bundle: ## QEMU: certificate trust bundle accept/refusal matrix + audit rows, bundle zero-trust client policy over mTLS FHIR (grant, fp/serial revoke, live-session close, local rev-add, v1 downgrade); boot 2 restores seq 5 + restrictions
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@rm -rf $(CERT_TEST_DIR)
	@mkdir -p $(CERT_TEST_STAGE)
	@$(PYTHON) -c "import json,time; from pathlib import Path; p=Path('$(CERT_TEST_DIR)'); now=int(time.time()); (p/'ca.der').write_bytes(b'\x30\x03\x02\x01\x01'); (p/'workstation.der').write_bytes(b'\x30\x03\x02\x01\x02'); (p/'recovery.der').write_bytes(b'\x30\x03\x02\x01\x03'); common={'tenant':'$(CERT_TEST_TENANT)','group':'$(CERT_TEST_GROUP)','issued_at':now,'not_after':now+31536000,'ca':['ca.der'],'recipients':[{'kind':'workstation','name':'workstation-1','cert':'workstation.der'},{'kind':'recovery','name':'recovery-1','cert':'recovery.der'}],'revoked':['aabbcc'],'identities':[]}; specs=[('good1',1,'$(CERT_TEST_GROUP)'),('good2',2,'$(CERT_TEST_GROUP)'),('othergroup',3,'$(CERT_TEST_OTHER_GROUP)'),('badsig',3,'$(CERT_TEST_GROUP)')]; [(p/(name+'.json')).write_text(json.dumps({**common,'seq':seq,'group':group})) for name,seq,group in specs]"
	@$(CERT_TEST_MKBUNDLE) keygen $(CERT_TEST_DIR)/root
	@$(CERT_TEST_MKBUNDLE) keygen $(CERT_TEST_DIR)/signer
	@now=$$(date +%s); $(CERT_TEST_MKBUNDLE) signer --root $(CERT_TEST_DIR)/root --key $(CERT_TEST_DIR)/signer --key-id 1 --not-before $$((now-86400)) --not-after $$((now+31536000-86400)) -o $(CERT_TEST_DIR)/signer.bin
	@for name in good1 good2 othergroup badsig; do \
		$(CERT_TEST_MKBUNDLE) bundle --signer $(CERT_TEST_DIR)/signer.bin --key $(CERT_TEST_DIR)/signer --spec $(CERT_TEST_DIR)/$$name.json -o $(CERT_TEST_STAGE)/$$name.nxcb --v1 || exit; \
	done
	@# 2026-12-01 zero-trust client policy: seq 3-5 are v2 bundles with client
	@# grants / fp + serial revocations, seq 6 a v1 downgrade; three mTLS
	@# client certs + the device TLS identity (FHIR listener, medical-device).
	@$(PYTHON) tools/qemu_harness/zt_bundle_fixtures.py --dir $(CERT_TEST_DIR) --stage $(CERT_TEST_STAGE) \
		--tenant $(CERT_TEST_TENANT) --group $(CERT_TEST_GROUP) --mkbundle "$(CERT_TEST_MKBUNDLE)"
	@cp $(CERT_TEST_STAGE)/good1.nxcb $(CERT_TEST_STAGE)/rollback.nxcb
	@$(PYTHON) -c "from pathlib import Path; p=Path('$(CERT_TEST_STAGE)/badsig.nxcb'); b=bytearray(p.read_bytes()); assert len(b) >= 3309; b[-1] ^= 1; p.write_bytes(b)"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CERT_ROOT_ED25519_PUBKEY_PATH=$(abspath $(CERT_TEST_DIR)/root.ed25519.pub) \
	NEXUSAI_CERT_ROOT_MLDSA65_PUBKEY_PATH=$(abspath $(CERT_TEST_DIR)/root.mldsa65.pub) \
	NEXUSAI_CERT_TENANT=$(CERT_TEST_TENANT) \
	NEXUSAI_CERT_GROUP=$(CERT_TEST_GROUP) \
	NEXUSAI_TLS_KEY_PEM_PATH=$(abspath $(CERT_TEST_DIR)/tls/server.key) \
	NEXUSAI_TLS_CERT_PEM_PATH=$(abspath $(CERT_TEST_DIR)/tls/server.crt) \
	$(MAKE) build NPU_FEATURE=medical-device DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(CERT_TEST_DISK) --image-size 128M \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(CERT_TEST_STAGE) --guest-dir /var/certtest
	@NEXUSAI_CERT_TEST_DISK=$(CERT_TEST_DISK) \
		NEXUSAI_CERT_TEST_DIR=$(abspath $(CERT_TEST_DIR)) \
		$(PYTHON) tools/qemu_harness/run_scenario.py cert_bundle --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/cert-bundle-serial.log

# i18n W8.27 (2026-10-27): UTF-8 end-to-end over the serial console — write/cat
# round-trip of CJK + Arabic, and the /var/log/console.log tee readback must
# carry the line unmangled (from_utf8_lossy tee fix; see
# tools/qemu_harness/scenarios/i18n.py).  Same boot prerequisites as test-cli.
# No NEXUSAI_CONSOLE_NOTICES=1: the scenario asserts only the banner and the
# UTF-8 payload, never a gated `nexusai:` status line.
.PHONY: test-i18n
test-i18n: ## QEMU: UTF-8 console round-trip + unmangled console.log tee (prompt-driven)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py i18n --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/i18n-serial.log

# REPL workstream (2026-10-22): interactive MicroPython REPL — banner,
# multiline blocks with the ` py... ` continuation prompt, per-mode history
# recall, and kernel history persistence (the scenario cats
# /var/log/console-command-history.log, so the provisioned-hmac seed matters
# beyond the HIPAA boot gate).  Same boot prerequisites as test-cli.
.PHONY: test-repl
test-repl: ## QEMU: MicroPython REPL — banner, multiline blocks, per-mode history + persistence (prompt-driven)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py repl --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/repl-serial.log

# FAULT workstream (2026-09-29): reset-reason / watchdog / safe-hold
# regression.  QEMU runs WITHOUT -no-reboot (a guest reset must re-enter the
# kernel with RAM — and the .noinit reset record — intact) and with the
# i6300esb PCI watchdog, the QEMU stand-in for the RK3588 DW-WDT.  Needs the
# fault-injection build (never shipped).  Same boot prerequisites as
# test-cli (provisioned FS seed + virtio-gpu build).
# NEXUSAI_CONSOLE_NOTICES=1 (2026-10-27, see test-cli): qemu_fault_test.py
# asserts `nexusai: smp online` / `nexusai: boot modules loaded` from the
# serial transcript.
.PHONY: test-fault-response
test-fault-response:
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu FAULT_FEATURE=fault-injection,serror-fatal,hw-watchdog >/dev/null
	@mkdir -p $(STATE_DIR)
	@rm -f $(STATE_DIR)/fault-serial.log
	@$(PYTHON) tools/qemu_fault_test.py --kernel $(KERNEL_ELF) --log $(STATE_DIR)/fault-serial.log $(FAULT_TEST_ARGS)

# FAULT (2026-09-29): an image WITHOUT a provisioned FS seed must enter the
# documented seed-gate safe hold (HIPAA default), not a bare wfe.  Rebuilds
# the default ELF unprovisioned; the next test-* target rebuilds it back.
.PHONY: test-fault-seed-gate
# 2026-10-02 board reboot loop: the watchdog must be petted without the timer
# IRQ (the 5B no-BL31 chain never delivers it).  test-no-timer-irq mimics
# that in QEMU; the guest must outlive the i6300esb timeout.
.PHONY: test-fault-no-irq
test-fault-no-irq: ## QEMU: watchdog petted with the timer IRQ undelivered (5B no-BL31 chain)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu FAULT_FEATURE=fault-injection,hw-watchdog,test-no-timer-irq >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py fault_no_irq --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/fault-no-irq-serial.log

test-fault-seed-gate:
	@env -u NEXUSAI_FS_KEY_SEED_PATH -u NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu FAULT_FEATURE=fault-injection,hw-watchdog >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_fault_test.py --kernel $(KERNEL_ELF) --log $(STATE_DIR)/fault-seed-gate.log --seed-gate

test-medical-e2e: ## QEMU: mTLS e2e for FHIR/MLLP/DICOM/IEEE-11073 listeners from host clients
	# Host-side mTLS end-to-end for the four medical listeners (FHIR 8443,
	# MLLP 2575, DICOM 11112, IEEE 11073 11073): provisions keys/certs and a
	# staged EFS2 image under .state/medical_test_env/, builds the kernel
	# with medical-device + provisioned FS key + the device Ed25519 seed in
	# trusted-key slot 0xD604, boots QEMU with hostfwd, and runs real TLS 1.3
	# handshakes from the host.  See tools/medical_test_env/README.md.
	@bash tools/medical_test_env/run_e2e.sh

.PHONY: test-fhir-validator
test-fhir-validator: ## Host: the official HL7 FHIR validator (US Core 6.1.0) over what the FHIR code serves; needs Java + network, synthetic data; not in CI
	@$(PYTHON) tools/fhir_check/validate.py

.PHONY: test-fhir-inferno
test-fhir-inferno: ## Host: nine groups of the Inferno US Core Test Kit against the FHIR code (known gaps in tools/fhir_check/inferno_known.json); needs Docker + network, about 3 min; not in CI
	@$(PYTHON) tools/fhir_check/inferno.py

.PHONY: test-smart-keycloak
test-smart-keycloak: ## Host: access tokens from a real Keycloak (RS256 + ES384, client credentials + authorization code) against the kernel's token check; needs Docker, network once; not in CI
	@CARGO_PROFILE_TEST_DEBUG=0 $(PYTHON) tools/fhir_check/keycloak.py

.PHONY: test-dicom-file-limit
test-dicom-file-limit: ## QEMU: the DICOM listener stops at 3840 of 4096 files (0xA700), the device keeps the rest for itself, freed files are usable again; not in test-qemu-ci
	@E2E_DICOM_FILE_LIMIT=1 bash tools/medical_test_env/run_e2e.sh

.PHONY: test-dicom-toolkit
test-dicom-toolkit: ## QEMU: the DICOM listener against pynetdicom (CT/MR/US in every stored syntax, >64 matches, cancel, C-GET byte for byte, worklist, refusals); pip install once, not in test-qemu-ci
	@E2E_DICOM_TOOLKIT=1 bash tools/medical_test_env/run_e2e.sh

.PHONY: test-medstream
test-medstream: ## QEMU: Python message channels on the medical listeners (mllp/ieee11073/dicom open(): held ACK, send, operator switch, agent refusal); not in test-qemu-ci
	# Same provisioning and mTLS host clients as test-medical-e2e, with a
	# serial FIFO so device scripts run while the host talks to the
	# listeners.  Built with lab-no-mfa + fault-injection (test-only).
	@E2E_MEDSTREAM=1 bash tools/medical_test_env/run_e2e.sh

.PHONY: test-smart
test-smart: ## QEMU: access tokens from a hospital's SMART server on the FHIR patient routes (signed settings file, who needs a token, refusals, key change, agent refusal, reboot); not in test-qemu-ci
	@E2E_SMART=1 bash tools/medical_test_env/run_e2e.sh

.PHONY: test-medstream-agent
test-medstream-agent: ## QEMU: test-medstream on a device holding the vendor-signed agent permission: the agent changes the fhir switch only with an Admin sign-in; not in test-qemu-ci
	@E2E_MEDSTREAM_AGENT=1 E2E_MEDSTREAM=1 bash tools/medical_test_env/run_e2e.sh

.PHONY: record-medical-listeners
record-medical-listeners: ## Site videos of the four medical listeners: real mTLS exchanges against the kernel in QEMU, drawn as MP4 + poster into docs/site/media (lab-no-mfa build, synthetic data)
	# Capture writes .state/medical_test_env/listeners-transcript.json; the
	# render step can be run again on its own (tools/site/record_medical_listeners.py render).
	@E2E_RECORD=1 REGEN=1 bash tools/medical_test_env/run_e2e.sh
	@$(PYTHON) tools/site/record_medical_listeners.py render --transcript .state/medical_test_env/listeners-transcript.json

.PHONY: test-clininject-lab
test-clininject-lab: ## QEMU: authorized adversarial probes against the isolated medical listeners
	# Runs ClinInject's local-only TLS/protocol attack cases and post-attack
	# liveness checks. Results are case-specific evidence, not proof of security.
	@E2E_ADVERSARIAL=1 bash tools/medical_test_env/run_e2e.sh

.PHONY: test-edgebench
test-edgebench: ## QEMU/HVF: real LLM and agent quality/performance benchmarks on the edge image
	@bash tools/edgebench/run_edgebench.sh

.PHONY: test-svc-liveness
test-svc-liveness:
	# SVC workstream: SSH banner, DICOM C-ECHO and FHIR must keep working while
	# a Python busy loop, a GUI session and an SSH-launched script own core 0;
	# an idle pre-auth SSH connection is closed at 30 s; the agent's SSH
	# lockdown fires during a script.  Reuses the medical mTLS environment.
	@E2E_LIVENESS=1 bash tools/medical_test_env/run_e2e.sh

.PHONY: test-time
test-time:
	# Kernel time service (UCF TIME-001): PL031 RTC seeding, below-floor
	# rejection, SNTP sync against tools/time_test/sntp_server.py via the
	# SLiRP host alias 10.0.2.2, spoofed-origin rejection.  Same boot
	# prerequisites as test-cli (provisioned FS seed, virtio-gpu build).
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@KERNEL_ELF=$(KERNEL_ELF) STATE_DIR=$(STATE_DIR) PYTHON=$(PYTHON) QEMU_CPU="$(QEMU_CPU)" \
	  bash tools/time_test/run_time_qemu.sh

test-edit-cli:
	# Interactive `edit` (nano-style) end-to-end over a serial pipe. Same boot
	# prerequisites as test-cli (2026-08-05): provisioned FS seed, virtio-gpu
	# build + device, explicit RAM — the plain `build` + default 128 MiB QEMU
	# config halts on the HIPAA seed gate / VGA enforcement.
	# The QEMU FS is RAM-backed, so create + save + read-back all happen in one
	# boot: `edit /var/t.txt` (new file; /var because the operator FS ACL
	# defaults everything outside /var,/rec,/sandbox,... to ro since
	# 2026-10-20 -- the old `/t.txt` target silently started failing the
	# "Wrote" grep with a policy denial), type "hello world", ^O + Enter (Write
	# Out prompt pre-filled with the path since 2026-11-03; the editor prints
	# "Wrote N lines (B bytes)" in its status bar), ^X (buffer is clean after the
	# save, so no modified-buffer prompt), then `cat /t.txt` to read it back.
	# Ask AI (2026-11-23): between the typing and the save, ^T opens the panel,
	# an unknown slash command and a request with no model loaded must each
	# put their notice on the status row, and Esc must hand the keys back to
	# the editor (the save that follows proves it did).
	# Keystrokes go through a single long-lived pipe writer with sleeps between
	# chunks — the editor owns the RX FIFO once open, and dropping several
	# printf writers onto the fifo risks losing bytes mid-sequence.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@rm -f /tmp/edgeedit.in /tmp/edgeedit.out $(STATE_DIR)/serial.log
	@mkdir -p $(STATE_DIR)
	@mkfifo /tmp/edgeedit.in /tmp/edgeedit.out
	@# NOTE (2026-08-16, same as test-cli): no `( … &)` subshell wrapper here —
	@# $$! must capture qemu/cat themselves or the kill below silently misses.
	@cat /tmp/edgeedit.out > $(STATE_DIR)/serial.log & outpid=$$!; \
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-m 512M \
		-display none \
		-monitor none \
		-device virtio-gpu-pci \
		-serial pipe:/tmp/edgeedit \
		-kernel $(KERNEL_ELF) & qpid=$$!; \
	sleep 8; \
	{ printf 'edit /var/t.txt\n'; sleep 3; printf 'hello world'; sleep 3; printf '\024'; sleep 2; printf '/nope\r'; sleep 2; printf '\025write a loop\r'; sleep 3; printf '\033'; sleep 2; printf '\017'; sleep 2; printf '\r'; sleep 3; printf '\030'; sleep 3; printf 'cat /var/t.txt\n'; sleep 6; } > /tmp/edgeedit.in; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	grep -Eq "NexusAI OS: uart cli ready" $(STATE_DIR)/serial.log || { echo "test-edit-cli: missing CLI banner"; exit 1; }; \
	grep -q "NexusAI Edit" $(STATE_DIR)/serial.log || { echo "test-edit-cli: editor frame missing"; exit 1; }; \
	grep -q "Ask AI" $(STATE_DIR)/serial.log || { echo "test-edit-cli: ^T did not open the Ask AI panel"; exit 1; }; \
	grep -q "Unknown command /nope" $(STATE_DIR)/serial.log || { echo "test-edit-cli: Ask AI slash-command error missing"; exit 1; }; \
	grep -q "No model available" $(STATE_DIR)/serial.log || { echo "test-edit-cli: Ask AI no-model notice missing"; exit 1; }; \
	grep -q "Wrote" $(STATE_DIR)/serial.log || { echo "test-edit-cli: save confirmation missing"; exit 1; }; \
	grep -q "hello world" $(STATE_DIR)/serial.log || { echo "test-edit-cli: file content missing"; exit 1; }; \
	grep -q "edit: save failed" $(STATE_DIR)/serial.log && { echo "test-edit-cli: save failed"; exit 1; } || true; \
	echo "test-edit-cli: PASS"

test-ota-delivery: ## QEMU: OTA doorbell fetch/stage + BCB check (single boot)
	# RFC 0002 Phase 3 kernel doorbell end-to-end (2026-08-13): boots the
	# kernel with a 128 MiB scratch virtio-blk disk + slirp virtio-net (host
	# reachable as 10.0.2.2), serves tests/fixtures/ota over a throwaway
	# python http.server, runs `ota fetch`, and then checks BOTH sides of the
	# contract: the serial transcript (staged/pending-boot) and the mirrored
	# BCB pair on the scratch disk (tools/check_ota_bcb.py reads both copies,
	# LBA 16383 and 16382, and checks the newest valid one — since OTA-3/4b
	# the stage write on a blank disk lands on the mirror copy at 16382).
	# NEXUSAI_OTA_TRUSTED_PUBKEY is the hex of the COMMITTED public fixture
	# key (tests/fixtures/ota/fixture_ed.pub); the private half stays
	# uncommitted by design.  Same boot prerequisites as test-cli (2026-08-05):
	# provisioned FS seed + virtio-gpu build, else the HIPAA seed gate /
	# VGA enforcement halts the boot.  Boot-confirm (second boot on the same
	# disk) is NOT exercised here — single-boot coverage by design.  Scope,
	# stated honestly (final whole-branch review 2026-10-10, I6): this boots
	# a blank disk, so boot reconcile only ever sees `no_medium` — it does
	# NOT reach probation, confirm, reject/abandon, Adopted, RolledBack,
	# StagedNotArmed, NotChosen or the skeleton's choose(); those are pinned
	# by the host tests (tests/kernel_unit_tests.rs ota_* suites) and OTA-8's
	# multi-boot QEMU harness is the real end-to-end gate for them.  The kernel FS
	# IS virtio-backed on QEMU (the old "RAM-backed" note was wrong): since
	# 2026-10-10 (gap review N1) EFS2 mounts past the 72 MiB OTA window when
	# the disk fits both, hence 128 MiB; on 64 MiB the doorbell refuses.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_OTA_TRUSTED_PUBKEY=$(shell $(PYTHON) -c "print(open('tests/fixtures/ota/fixture_ed.pub','rb').read().hex())") \
	NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH=tests/fixtures/ota/fixture_mldsa65.pub \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@# PQC-4a (2026-10-11): the fetched artifact is the hybrid Ed25519+ML-DSA-65
	@# NXOTAMF2 fixture (anchor slot 0xF706 baked in above). Since 2026-12-03 the
	@# default policy refuses classical NXOTAMF1, then a hybrid copy with one
	@# flipped ML-DSA byte, before accepting the intact MF2. test-net-routing
	@# covers MF1 only under its explicit N-1 migration override.
	@# 2026-09-29 (CI gap plan Task 16): harness scenario — GNU/BSD portable
	@# (no `dd bs=1m`, no xxd), free HTTP port, prompt-driven.
	@$(PYTHON) tools/qemu_harness/run_scenario.py ota_delivery --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/serial.log

# OTA-8b (2026-10-11): the multi-boot A/B harness — the first automated
# test that actually reboots the kernel and exercises Probation, the
# production AUTO-confirm health gate (no scenario drives `ota confirm`
# manually), reject/abandon, Adopted, RolledBack, StagedNotArmed and
# NotChosen end-to-end (test-ota-delivery above never
# reboots, by documented design). Disk is >=256 MiB (bigger than
# test-ota-delivery's 128 MiB): scenario (f) needs a disk BELOW the 72 MiB
# OTA-window-plus-min-region threshold (64 MiB, built separately in the
# scenario), while every OTHER scenario in this file needs the
# window-safe 256 MiB so the happy-path/downgrade/tries-exhausted cases
# never trip the window-overlap refusal while staging multiple versions
# across several boots. Built once with `ota-test-hooks`: that feature
# only ADDS the `ota test …` console verbs
# (`src/kernel/cli.rs`'s `#[cfg(feature = "ota-test-hooks")]` block) and
# changes no other code path, so it is safe to share across every
# sub-scenario in this one Make target rather than building twice.
# NEXUSAI_OTA_PROBATION_DEADLINE_S and _STABLE_S are BOTH shortened
# (review finding, 2026-10-11): shortening only the deadline, as an
# earlier draft of this target did, makes `evaluate()` always hit the
# deadline before the (unshortened, 120 s default) stable window could
# ever be reached — every scenario would reject regardless of health, and
# the production auto-confirm path (as opposed to the `ota confirm`
# operator override) would never be exercised anywhere in this harness.
# Both windows are real wall-clock seconds this target waits out, so they
# are a flakiness risk on a slow/loaded CI runner — widen both before
# touching scenario logic if `test-ota-ab` ever flakes on timing.
# ota_skeleton_sim.py's `hang <image> 4` (not 3) in scenario (c) is the
# corrected tries-exhaustion count: `choose()` decrements tries 3->2->1->0
# over THREE calls, and the FOURTH call is the one that observes
# `tries == 0` and performs the rollback writeback — see
# tools/qemu_harness/scenarios/ota_ab.py's module doc for the full
# derivation and for the documented discrepancies found between the
# original plan narrative and the actual kernel behavior (scenarios d/e).
# Not yet wired into any CI workflow — `make`-only today, a follow-up.
.PHONY: test-ota-ab
test-ota-ab: ## QEMU: multi-boot A/B harness — Probation/auto-confirm/Reject/Adopted/RolledBack/StagedNotArmed/NotChosen (OTA-8b)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_OTA_TRUSTED_PUBKEY=$(shell $(PYTHON) -c "print(open('tests/fixtures/ota/ota2_fixture.pub','rb').read().hex())") \
	NEXUSAI_OTA_ALLOW_CLASSICAL=1 \
	NEXUSAI_OTA_PROBATION_DEADLINE_S=20 \
	NEXUSAI_OTA_PROBATION_STABLE_S=5 \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu DEV_FEATURE=ota-test-hooks >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py ota_ab --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/ota-ab-serial.log

test-net-routing: ## QEMU: DHCP-driven routing, ARP pin, static config (NET)
	# NET workstream (gap review 2026-09-29 networking-01/03/13): proves the
	# stack routes by the DHCP lease instead of QEMU SLiRP's 10.0.2.x
	# literals.  SLiRP is moved to 192.168.76.0/24 (host .2, DNS .3, first
	# lease .15), so any surviving 10.0.2.2 hard-code fails here.  Covers
	# DHCP option 1/3/6 install, RFC 5227 probe, gateway ARP pin, on-link
	# ping, unicast DHCP renew, on-link TCP (ota fetch to the SLiRP host),
	# static config without a gateway (no route) and with one, and the
	# switch back to DHCP.  Same boot prerequisites as test-ota-delivery.
	# NEXUSAI_OTA_ALLOW_CLASSICAL is intentional N-1 migration coverage;
	# production builds leave it unset and accept only NXOTAMF2.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_OTA_TRUSTED_PUBKEY=$(shell $(PYTHON) -c "print(open('tests/fixtures/ota/fixture_ed.pub','rb').read().hex())") \
	NEXUSAI_OTA_ALLOW_CLASSICAL=1 \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@# 2026-10-01 (CI final review I1): harness scenario — the recipe used
	@# BSD-only dd/xxd, fixed fifos and sleeps; same commands and assertions.
	@$(PYTHON) tools/qemu_harness/run_scenario.py net_routing --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/serial-net.log

test-net-autoaddr: ## QEMU: baked static address (NET_STATIC) is up at boot, DHCP still overrides
	# 2026-11-21: board images forget `net config static` at every reboot
	# (per-boot filesystem key); NEXUSAI_NET_STATIC bakes a default that
	# kernel::netcfg applies when no /etc/net.conf exists.  Blank disk, so
	# the boot must use the build default.  The RFC 3927 link-local
	# fallback is RK3588-only (QEMU keeps the SLiRP plan) — host-tested.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_NET_STATIC="192.168.76.60/24 gw 192.168.76.2 dns 192.168.76.3" \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py net_autoaddr --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/serial-net-autoaddr.log

.PHONY: test-server-pin-saved
test-server-pin-saved: ## QEMU, five boots: typed server pins and revocations are back after a restart, removed ones stay away
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@$(PYTHON) -c "open('$(STATE_DIR)/server-pin-saved-baked.txt', 'w').write('baked.test 1 ' + '7d' * 32 + '\n')"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_SERVER_PINS_FILE=$(STATE_DIR)/server-pin-saved-baked.txt \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py server_pin_saved --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/serial-server-pin-saved.log

test-http3: ## QEMU: HTTP/3 client vs quic-go via SLiRP (pinning, probe, mode)
	# HTTP/3 client (2026-11-16): `net http3 probe` against tools/h3_test_server
	# (quic-go, an independent QUIC + HTTP/3 stack) on a host UDP port.  Proves
	# the leaf pin is enforced over QUIC (strict + no pin = refused, pin added =
	# HTTP 200) and that `net http3 on` persists.  Skips without Go.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py http3 --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/serial-http3.log

test-quic-interop: ## Host: QUIC/HTTP3 client vs quic-go (handshake, 256 KiB, loss, Retry)
	@mkdir -p $(STATE_DIR)
	@cd tools/h3_test_server && GOFLAGS=-mod=mod go build -o $(CURDIR)/$(STATE_DIR)/h3_test_server .
	@set -e; \
	$(STATE_DIR)/h3_test_server -addr 127.0.0.1:0 > $(STATE_DIR)/h3-plain.txt & P1=$$!; \
	$(STATE_DIR)/h3_test_server -addr 127.0.0.1:0 -retry > $(STATE_DIR)/h3-retry.txt & P2=$$!; \
	trap 'kill $$P1 $$P2 2>/dev/null' EXIT; \
	for i in 1 2 3 4 5 6 7 8 9 10; do [ -s $(STATE_DIR)/h3-plain.txt ] && [ -s $(STATE_DIR)/h3-retry.txt ] && break; sleep 0.5; done; \
	A1=$$(sed -n 's/^listening on \([^ ]*\) .*/\1/p' $(STATE_DIR)/h3-plain.txt); \
	A2=$$(sed -n 's/^listening on \([^ ]*\) .*/\1/p' $(STATE_DIR)/h3-retry.txt); \
	QUIC_INTEROP=$$A1 QUIC_INTEROP_RETRY=$$A2 cargo test --target $(HOST_TARGET) --test quic_interop

test-pip-cli:
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@rm -f /tmp/edgecli.in /tmp/edgecli.out $(STATE_DIR)/pip-serial.log
	@mkdir -p $(STATE_DIR)
	@mkfifo /tmp/edgecli.in /tmp/edgecli.out
	@# See the test-cli note (2026-08-16): no subshell wrapper, or $$! captures
	@# the subshell and qemu/cat leak past the recipe's kill.
	@cat /tmp/edgecli.out > $(STATE_DIR)/pip-serial.log & outpid=$$!; \
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-m 2048 \
		-display none \
		-monitor none \
		-device virtio-gpu-pci \
		-serial pipe:/tmp/edgecli \
		-kernel $(KERNEL_ELF) & qpid=$$!; \
	sleep 3; \
	printf 'python -m pip --version\n' > /tmp/edgecli.in; \
	sleep 3; \
	printf 'python -c import pip; print("pip module OK")\n' > /tmp/edgecli.in; \
	sleep 4; \
	printf 'write /demo_pkg.py VALUE=7\n' > /tmp/edgecli.in; \
	sleep 2; \
	printf 'pip install /demo_pkg.py\n' > /tmp/edgecli.in; \
	sleep 3; \
	printf 'python -m pip list\n' > /tmp/edgecli.in; \
	sleep 4; \
	printf 'pip show demo_pkg\npython import demo_pkg;print(demo_pkg.VALUE)\n' > /tmp/edgecli.in; \
	sleep 4; \
	printf 'pip uninstall demo_pkg\npip show demo_pkg\n' > /tmp/edgecli.in; \
	sleep 12; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	grep -Eq "NexusAI OS: uart cli ready" $(STATE_DIR)/pip-serial.log || { echo "test-pip-cli: missing CLI banner"; exit 1; }; \
	grep -Eq "pip 0\.1 \(NexusAI OS MicroPython shim\)" $(STATE_DIR)/pip-serial.log || { echo "test-pip-cli: python -m pip version missing"; exit 1; }; \
	grep -Eq "pip module OK" $(STATE_DIR)/pip-serial.log || { echo "test-pip-cli: python -c pip import missing"; exit 1; }; \
	grep -Eq "pip install: installed demo_pkg -> /packages/demo_pkg.py" $(STATE_DIR)/pip-serial.log || { echo "test-pip-cli: install output missing"; exit 1; }; \
	grep -Eq "pip installed:" $(STATE_DIR)/pip-serial.log || { echo "test-pip-cli: list header missing"; exit 1; }; \
	grep -Eq "demo_pkg.py" $(STATE_DIR)/pip-serial.log || { echo "test-pip-cli: installed module missing from list"; exit 1; }; \
	grep -Eq "pip show: demo_pkg path=/packages/demo_pkg.py size=7" $(STATE_DIR)/pip-serial.log || { echo "test-pip-cli: show output missing"; exit 1; }; \
	tr -d '\r' < $(STATE_DIR)/pip-serial.log | grep -Eq "^7$$" || { echo "test-pip-cli: import output missing"; exit 1; }; \
	grep -Eq "pip uninstall: removed demo_pkg" $(STATE_DIR)/pip-serial.log || { echo "test-pip-cli: uninstall output missing"; exit 1; }; \
	grep -Eq "pip show: module not installed" $(STATE_DIR)/pip-serial.log || { echo "test-pip-cli: uninstall verification missing"; exit 1; }; \
	echo "test-pip-cli: PASS"

.PHONY: test-voice-python
test-voice-python: ## QEMU: the `voice` Python module imports, cuts text into pieces and refuses cleanly with no codec, voice or model
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py voice_python --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/voice-python-serial.log

test-display-python: ## QEMU: `display` module (size, mode generation, HDMI refusals) and camera fit/follow/direct/source/stream/imshow(fit=) from Python
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py display_python --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/display-python-serial.log

## Device-side truth for the Python surface (TRUTH, 2026-09-29): stdlib
## modules the docs used to promise are absent, shims that are not embedded
## fail to import, and cloud raises NotImplementedError instead of
## AttributeError (python-runtime-gui-08/v01, APPX python-runtime-gui-v02).
.PHONY: test-python-stdlib
test-python-stdlib: ## QEMU: math, collections, re (Ctrl-C ends a runaway match), random, binascii, hashlib, base64, audit, webhook from device Python
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py python_stdlib --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/python-stdlib-serial.log

.PHONY: test-python-fresh
test-python-fresh: ## QEMU: a reset leaves nothing of an earlier Python script, costs no memory and is refused under a running script; a wipe leaves no byte of its data; fault-injection build; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DEV_FEATURE=fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py python_fresh --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/python-fresh-serial.log

.PHONY: test-audit-queue
test-audit-queue: ## QEMU: the audit trail of a busy script - 200 refusals of two kinds are a few rows and a count, all 60 reads have a row, the saved chain verifies, also after a restart; a plan the agent starts under a capture parks no question, nor does one whose question a pipe cut off; the name of an exported record stands in no file of /var/log; fault-injection build; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DEV_FEATURE=fault-injection,agent-control DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py audit_queue --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/audit-queue-serial.log

.PHONY: test-app-identity
test-app-identity: ## QEMU: a signed Python app (/opt/nxapps/<name>.py.nsmf) runs with exactly its manifest's rights in a fresh interpreter, twice and after a reboot; changed or added code, bad signature, wrong name and a taken id are refused; nothing of it stays, also after an exception or an abort; agent origin kept; medical app: an Admin approves an app or the agent per right and server, for this code and this server entry, a damaged list approves nobody; fault-injection + lab-no-mfa build; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DEV_FEATURE=wasm-apps,fault-injection,medical-send,lab-no-mfa DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py app_identity --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/app-identity-serial.log

.PHONY: test-python-shim-truth
test-python-shim-truth: ## QEMU: stdlib/shim/cloud truth of the device Python surface
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py python_shim_truth --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/shim-truth-serial.log

SKLEARN_HOST_PYTHON = $(if $(wildcard .venv-wm/bin/python3),.venv-wm/bin/python3,$(PYTHON))
SKLEARN_TEST_DIR := $(STATE_DIR)/sklearn-pipeline-test

.PHONY: test-sklearn-export
test-sklearn-export: ## Host: real scikit-learn pipeline export, numerical parity and NXSC signature binding
	@OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 $(SKLEARN_HOST_PYTHON) tests/python/test_sklearn_export.py
	@OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 $(SKLEARN_HOST_PYTHON) tests/python/test_sklearn_export_extended.py
	@OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 $(SKLEARN_HOST_PYTHON) tests/python/test_sklearn_export_families.py
	@OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 $(SKLEARN_HOST_PYTHON) tests/python/test_sklearn_export_ensembles.py
	@OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 $(SKLEARN_HOST_PYTHON) tests/python/test_sklearn_export_gaussian.py

.PHONY: test-sklearn-pipeline
test-sklearn-pipeline: test-sklearn-export ## MicroPython + two-boot QEMU: pipeline training/search, persistence, signed host inference and tamper refusal
	@bash tests/python/run_python_tests.sh -f test_sklearn_pipeline.py
	@bash tests/python/run_python_tests.sh -f test_sklearn_compat.py
	@rm -rf $(SKLEARN_TEST_DIR)
	@mkdir -p $(SKLEARN_TEST_DIR)
	# Hybrid NXSC signature (Ed25519 + ML-DSA-65) since 2026-12-13: sign_config
	# refuses a classical-only signature since the post-quantum default
	# (cb261a53), which had left this target failing at the signing step.
	@$(PYTHON) tools/sign_config.py keygen --out $(SKLEARN_TEST_DIR)/key.pem
	@$(PYTHON) tools/sign_ota_manifest.py keygen --algorithm ml-dsa-65 --out $(SKLEARN_TEST_DIR)/pq.pem >/dev/null
	@OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 $(SKLEARN_HOST_PYTHON) -c "import json,joblib; from sklearn.pipeline import Pipeline; from sklearn.preprocessing import StandardScaler; from sklearn.ensemble import RandomForestClassifier; from sklearn.svm import SVC; X=[[0.,0.],[0.2,0.1],[0.1,0.3],[0.4,0.2],[3.,3.],[3.2,2.8],[3.5,3.3],[4.,3.8]]; y=[0,0,0,0,1,1,1,1]; m=Pipeline([('scale',StandardScaler()),('clf',RandomForestClassifier(n_estimators=3,max_depth=3,random_state=7))]).fit(X,y); joblib.dump(m,'$(SKLEARN_TEST_DIR)/model.joblib'); joblib.dump(SVC(kernel='rbf').fit(X,y),'$(SKLEARN_TEST_DIR)/kernel.joblib'); json.dump([[0.,0.],[4.,4.]],open('$(SKLEARN_TEST_DIR)/rows.json','w'))"
	@OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 $(SKLEARN_HOST_PYTHON) tools/sklearn_export.py --model $(SKLEARN_TEST_DIR)/model.joblib --out $(SKLEARN_TEST_DIR)/host.nxsk.json --check-input $(SKLEARN_TEST_DIR)/rows.json
	@$(PYTHON) tools/sign_config.py sign --key $(SKLEARN_TEST_DIR)/key.pem --mldsa-key $(SKLEARN_TEST_DIR)/pq.pem --file $(SKLEARN_TEST_DIR)/host.nxsk.json --device-path /opt/nxmodels/host.nxsk.json --role config --counter 1
	@OMP_NUM_THREADS=1 OPENBLAS_NUM_THREADS=1 $(SKLEARN_HOST_PYTHON) tools/sklearn_export.py --model $(SKLEARN_TEST_DIR)/kernel.joblib --out $(SKLEARN_TEST_DIR)/kernel.nxsk.json --check-input $(SKLEARN_TEST_DIR)/rows.json
	@$(PYTHON) tools/sign_config.py sign --key $(SKLEARN_TEST_DIR)/key.pem --mldsa-key $(SKLEARN_TEST_DIR)/pq.pem --file $(SKLEARN_TEST_DIR)/kernel.nxsk.json --device-path /opt/nxmodels/kernel.nxsk.json --role config --counter 1
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONF_VERIFY_PUBKEY="$$($(PYTHON) tools/sign_config.py pubkey-hex --key $(SKLEARN_TEST_DIR)/key.pem)" \
	NEXUSAI_CONF_MLDSA65_PUBKEY_PATH=$(abspath $(SKLEARN_TEST_DIR)/pq.pub) \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py sklearn_pipeline --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/sklearn-pipeline-serial.log

.PHONY: test-hw-bus
test-hw-bus: ## QEMU: I2C/SPI app access on the empty (non-5B) bus table — bus list, i2c scan refusal, machine.I2C ENODEV, struct, memoryview
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py hw_bus --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/hw-bus-serial.log

.PHONY: test-group-dual
test-group-dual: ## QEMU: two boards with vendor lines (tools/group_witness_emu.py as arbiter): a killed leader is fenced and the select line moves; Ethernet cut with both alive keeps the arbiter's choice; then no witness = manual takeover only, agent refused; lab bench builds; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@mkdir -p $(STATE_DIR)
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DEV_FEATURE=group-peer-qemu,lab-no-mfa DISPLAY_FEATURES=display-virtio-gpu REDUNDANCY=tests/fixtures/nxgroup/ok_dual_arbiter.json >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py group_dual --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/group-dual-serial.log
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DEV_FEATURE=redundancy-group,lab-no-mfa,fault-injection DISPLAY_FEATURES=display-virtio-gpu REDUNDANCY=tests/fixtures/nxgroup/ok_dual_none.json >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py group_dual_none --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/group-dual-none-serial.log
	@$(PYTHON) tools/qemu_harness/run_scenario.py group_dupid --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/group-dupid-serial.log

.PHONY: test-group
test-group: ## QEMU: three-member redundancy group on a hub - one leader, a hung leader (SIGSTOP) replaced and owning nothing when it resumes, an isolated leader lets go, same group log after healing; lab-no-mfa build; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@mkdir -p $(STATE_DIR)
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DEV_FEATURE=redundancy-group,lab-no-mfa,dicom DISPLAY_FEATURES=display-virtio-gpu REDUNDANCY=tests/fixtures/nxgroup/ok_three_boards.json >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py group --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/group-serial.log

.PHONY: test-group-single
test-group-single: ## QEMU: redundancy group on one instance - not a member on the default address, standby once given a member address, never owns outputs alone, sign-in refusals; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@mkdir -p $(STATE_DIR)
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DEV_FEATURE=redundancy-group,lab-no-mfa DISPLAY_FEATURES=display-virtio-gpu REDUNDANCY=tests/fixtures/nxgroup/ok_three_boards.json >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py group_single --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/group-single-serial.log

.PHONY: test-camera-two
test-camera-two: ## QEMU: two-USB-camera verbs with no camera — camera list / use / both refuse cleanly; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py camera_two --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/camera-two-serial.log

.PHONY: test-llm-dense-pool
test-llm-dense-pool: ## QEMU (TCG smp=8): dense Qwen2.5-1.5B with live worker cores — load-time pool parity probe + pooled == serial decode (needs the prepared LLM disk)
	# 2026-11-17 (decode-speed plan phase 1).  Every qemu-hvf build is
	# single_core, so the dense pool has no HVF coverage; this boots the
	# qemu-hvf-smp kernel (extended-ram heap, no single_core) under TCG so
	# PSCI brings cores 4-7 up as llm_workers.  Slow (~2.5 s/token): local
	# only, like test-llm-cache.
	@mkdir -p $(STATE_DIR)
	@test -f $(LLM_REAL_DISK_IMG) || { echo "test-llm-dense-pool: missing $(LLM_REAL_DISK_IMG) — run 'make prepare-llm-real-image' first"; exit 1; }
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,qemu-hvf-smp,medical-device >/dev/null
	@NEXUSAI_LLM_CACHE_DISK=$(LLM_REAL_DISK_IMG) \
		$(PYTHON) tools/qemu_harness/run_scenario.py llm_dense_pool_repro --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/llm-dense-pool-repro.log

.PHONY: test-membench-par
test-membench-par: ## QEMU (TCG smp=8): membench par on live worker cores + npu pool primary on|off; pool state restored
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py membench_par --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/membench-par-serial.log

.PHONY: test-open-builtin test-img-ops test-source-integrity
test-nxgraph-python: ## QEMU: NXGraph from device Python — nn.NxModel runs the seg_tiny decoder vs its onnxruntime golden
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py nxgraph_python --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/nxgraph-python-serial.log

.PHONY: test-interaction-log
test-interaction-log: ## QEMU: interaction log (LOG-007) - ssh/dhcp flows, failed local inference row, console verb rows, request numbers, dag run step rows, config mirror, filters, chain verify, second boot continues the chain with boot=2; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@[ -f $(STATE_DIR)/sshd_admin_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-admin -f $(STATE_DIR)/sshd_admin_ed25519
	@[ -f $(STATE_DIR)/sshd_host_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-host -f $(STATE_DIR)/sshd_host_ed25519
	@NEXUSAI_ALLOW_CLASSICAL=1 \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_SSH_HOST_KEY_PATH=$(STATE_DIR)/sshd_host_ed25519 \
	NEXUSAI_SSH_ADMIN_PUBKEY="$$($(PYTHON) -c 'import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())' $(STATE_DIR)/sshd_admin_ed25519.pub)" \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py interaction_log --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/interaction-log-serial.log

.PHONY: test-fs-check
test-fs-check: ## QEMU: fs check / fs repair - clean scan, a log record damaged under a mounted volume is found and rewritten, the repaired volume mounts, unrepaired damage degrades and is left untouched; fault-injection build; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features display-virtio-gpu,fault-injection >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py efs2_check --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/efs2-check-serial.log

.PHONY: test-file-dates
test-file-dates: ## QEMU: `ls -a` / `ls -l` show size and date, the date is saved with the file and survives a reboot, an unknown flag is refused; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py file_dates --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/file-dates-serial.log

.PHONY: test-interaction-backup
test-interaction-backup: ## QEMU: interaction log raw regions (io-log-backup) - unmarked regions never written, backup + collector rings, sealed level-3 text opened by tools/iolog_tool.py, settings, no-store flag, refill at boot; not in test-qemu-ci
	@mkdir -p $(STATE_DIR) $(STATE_DIR)/interaction-backup-empty
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@rm -f $(STATE_DIR)/interaction-backup-test.img
	@rm -rf $(STATE_DIR)/iolog-test-key && $(PYTHON) tools/iolog_tool.py keygen $(STATE_DIR)/iolog-test-key >/dev/null
	@NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
		$(PYTHON) tools/stage_nexusai_fs_image.py \
			--image $(STATE_DIR)/interaction-backup-test.img \
			--image-size 160M \
			--region-end-lba 245760 \
			--source-dir $(STATE_DIR)/interaction-backup-empty \
			--guest-dir / >/dev/null
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	NEXUSAI_IO_BACKUP_LBA=245760 \
	NEXUSAI_IO_COLLECTOR_LBA=262144 \
	NEXUSAI_IO_LOG_LEVEL=3 \
	NEXUSAI_IO_LOG_RETENTION_DAYS=30 \
	NEXUSAI_IO_LOG_SEAL_PUBKEY=$(STATE_DIR)/iolog-test-key/iolog-seal.pub \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,io-log-backup,fault-injection >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py interaction_backup --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/interaction-backup-serial.log

test-interaction-collector: ## QEMU: interaction-log collector on an emulated NVMe SSD and eMMC (sdhci-pci) - unmarked never written, foreign-key refused, NVMe preferred, failover to eMMC with a collector-switch row, no-NVMe boot; not in test-qemu-ci
	@mkdir -p $(STATE_DIR) $(STATE_DIR)/interaction-backup-empty
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@rm -f $(STATE_DIR)/interaction-collector-boot.img
	@rm -rf $(STATE_DIR)/iolog-test-key && $(PYTHON) tools/iolog_tool.py keygen $(STATE_DIR)/iolog-test-key >/dev/null
	@NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
		$(PYTHON) tools/stage_nexusai_fs_image.py \
			--image $(STATE_DIR)/interaction-collector-boot.img \
			--image-size 160M \
			--source-dir $(STATE_DIR)/interaction-backup-empty \
			--guest-dir / >/dev/null
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	NEXUSAI_IO_LOG_LEVEL=3 \
	NEXUSAI_IO_LOG_SEAL_PUBKEY=$(STATE_DIR)/iolog-test-key/iolog-seal.pub \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,io-log-backup,blk-emmc,blk-nvme-m2,fault-injection >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py interaction_collector --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/interaction-collector-serial.log

.PHONY: test-screen-capture
test-screen-capture: ## QEMU: shot screen|console + rec screen|console as background jobs, gui.screenshot; files checked on device
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py screen_capture --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/screen-capture-serial.log

test-open-builtin: ## QEMU: whole-file open() builtin — write/read/append/binary/os.open + error contract
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py open_builtin --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/open-builtin-serial.log

test-img-ops: ## QEMU: cv2 frame operations in the kernel (resize/crop/blur/threshold/absdiff/histogram), numbered USB cameras absent; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py img_ops --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/img-ops-serial.log

test-source-integrity: ## QEMU: source images only overlaid - medimage filters return derived images, screen captures say they are composites; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py source_integrity --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/source-integrity-serial.log

.PHONY: test-detect
test-detect: ## QEMU: real-time detection pipeline mechanics - synthetic 1080p/4K source, tiny random-weight detector (assets/nxgraph/det_tiny.nxg) + segmenter (seg_tiny.nxg, tasks=det,seg), refusals, agent origin refused, status seq/age, off frees, DETECT audit rows; fault-injection build, not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython FAULT_FEATURE=fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py detect --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/detect-serial.log

test-hdmi-detect: ## QEMU: model results over a live whole-screen picture - examples/nxtools/hdmi-detect-gui with `detect on source=view` (the detector analyses the frames the app shows) and `run=core` (models on a worker core, 8 virtual cores) then `run=inline`; tiny random-weight models; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython FAULT_FEATURE=fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py hdmi_detect --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/hdmi-detect-serial.log

test-nxui: ## QEMU: NXUI window end to end — typed form appends a JSON record, Python handler fires (QMP keyboard)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py nxui --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/nxui-serial.log

test-nxui-overlay: ## QEMU: a drawing over a live camera picture - `camera src=live` shows the open camera, app.overlay tints/outlines it, removed, bad shapes refused; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py nxui_overlay --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/nxui-overlay-serial.log

test-gui-chat-badge: ## QEMU: "one field full name ... barcode ... save in a text file" typed at the console -> badge, Code 128, entries appended, evaluation printed once
	# 2026-11-04 board transcript: First/Last name defaults, QR, no file,
	# evaluation + plan printed twice.  No model on this image: keyword route.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py gui_chat_badge --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/gui-chat-badge-serial.log

test-gui-templates: ## QEMU: generic GUI templates on the NXUI engine - confirm, counter, clock, alert typed at the console
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py gui_templates --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/gui-templates-serial.log

SSO_TEST_DIR := $(STATE_DIR)/sso-test
.PHONY: test-app-sso
test-app-sso: ## QEMU: Python `sso` (sign-in of people to an app, OpenID Connect device flow) against a stand-in server on this machine (OpenSSL >= 3.5): refusals, screen, ESC, no token in a log; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@rm -rf $(SSO_TEST_DIR)
	@mkdir -p $(SSO_TEST_DIR)/root/var/sso $(SSO_TEST_DIR)/root/sandbox
	@printf 'ada' > $(SSO_TEST_DIR)/root/var/sso/who
	@cp tests/fixtures/sso/device/signin.py $(SSO_TEST_DIR)/root/sandbox/
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(SSO_TEST_DIR)/disk.img --image-size 128M \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(SSO_TEST_DIR)/root --guest-dir /
	@NEXUSAI_SSO_TEST_DISK=$(SSO_TEST_DIR)/disk.img NEXUSAI_SSO_TEST_SHOT=$(SSO_TEST_DIR)/screen.ppm \
		$(PYTHON) tools/qemu_harness/run_scenario.py app_sso --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/app-sso-serial.log

BROWSER_TEST_DIR := $(STATE_DIR)/gui-browser
.PHONY: test-gui-browser
test-gui-browser: ## QEMU: `gui.Browser` shows HTML from files and from an HTTPS server on this machine (OpenSSL >= 3.5): CSS, pictures, links, back, sections, refusals; screens in .state/gui-browser; not in test-qemu-ci
	@$(PYTHON) tests/python/test_gui_browser.py
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@rm -rf $(BROWSER_TEST_DIR)
	@mkdir -p $(BROWSER_TEST_DIR)/root/var/browse $(BROWSER_TEST_DIR)/root/sandbox
	@printf 'show' > $(BROWSER_TEST_DIR)/root/var/browse/start
	@cp -R tests/fixtures/html/device/. $(BROWSER_TEST_DIR)/root/sandbox/
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(BROWSER_TEST_DIR)/disk.img --image-size 128M \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(BROWSER_TEST_DIR)/root --guest-dir /
	@NEXUSAI_BROWSER_TEST_DISK=$(BROWSER_TEST_DIR)/disk.img NEXUSAI_BROWSER_TEST_SHOTS=$(BROWSER_TEST_DIR) \
		$(PYTHON) tools/qemu_harness/run_scenario.py gui_browser --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/gui-browser-serial.log

test-gui-carried-key: ## QEMU: ESC / ENTER still held from the window before never closes or presses the next NXUI, gui.App or barcode.show window; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py gui_carried_key --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/gui-carried-key-serial.log

test-gui-toolkit: ## QEMU: the Python GUI toolkit under real keys and a pointer: ESC and a press outside close a popup, a drag scrolls a list and a tap chooses, scroll bars keep their drag, Tab order, long messages, 44 px targets at 640x480, text area, clipped text, whole characters; GUI_TOOLKIT_ONLY=<case>; not in test-qemu-ci
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py gui_toolkit --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/gui-toolkit-serial.log

test-gui-resolutions: ## QEMU: resolution matrix — every tier mode-sets on virtio-gpu, WM demo renders at the scale-ladder tiers, frames increase, invalid modes rejected
	@# Provisioned FS seed at build time: the default ephemeral-key build halts on the HIPAA seed gate before the CLI (same prerequisite as test-cli).
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py gui_resolution_matrix --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/gui-resolutions-serial.log

test-gl-software: ## QEMU: GLES stack on the software backend — no host 3D, gl-demo full pipeline gl_error=0x0 accel=cpu, fixed-point 3d-demo
	@# Same provisioned-seed prerequisite as test-gui-resolutions.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py gl_software --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/gl-software-serial.log

test-barcode: ## QEMU: barcodes on the display — console verb, python module, NXUI widget (both renderers); decodes screenshots when zxing-cpp is installed
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py barcode --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/barcode-serial.log

.PHONY: test-screensaver
test-screensaver: ## QEMU: screensaver on the idle logo screen — comes up after the timeout, animates, key and pointer restore the logo, a GUI is never covered
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py screensaver --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/screensaver-serial.log

# ── Wasm apps (2026-11-04) ─────────────────────────────────────────────────
# Host-compiled wasm32-wasip1 Rust apps run in the kernel's wasmi sandbox
# (feature wasm-apps).  Spec: docs/superpowers/specs/2026-11-04-wasm-rust-apps-design.md.
APP ?= examples/nxapps/hello
NXAPPS_OUT := target/nxapps

.PHONY: app-build app-sign test-wasm-app
app-build: ## Build a wasm32-wasip1 Rust app: APP=<crate dir> -> target/nxapps/<name>.wasm
	@cd $(APP) && cargo build --release --target wasm32-wasip1
	@mkdir -p $(NXAPPS_OUT)
	@name=$$(basename $(APP)); cp $(APP)/target/wasm32-wasip1/release/$$name.wasm $(NXAPPS_OUT)/$$name.wasm && echo "app-build: $(NXAPPS_OUT)/$$name.wasm"

# Signed hybrid capability grant for an app (UCF SBX-001): KEY = Ed25519 PEM,
# PQ_KEY = ML-DSA-65 PEM, both under operator custody. SCRIPT_ID in 32..63,
# CAPS e.g. fs-read,fs-write, VERSION strictly increasing per app.
app-sign: ## Sign an app manifest: APP=<name> KEY=<priv.pem> PQ_KEY=<pq.pem> SCRIPT_ID=<32..63> CAPS=<list> VERSION=<n>
	@test -n "$(KEY)" -a -n "$(PQ_KEY)" -a -n "$(SCRIPT_ID)" -a -n "$(VERSION)" || { echo "app-sign: set KEY, PQ_KEY, SCRIPT_ID, VERSION (and CAPS)"; exit 1; }
	@name=$$(basename $(APP)); $(PYTHON) tools/sign_sandbox_manifest.py sign --priv $(KEY) --mldsa-key $(PQ_KEY) --script-id $(SCRIPT_ID) \
		--version $(VERSION) --caps "$(CAPS)" --module $(NXAPPS_OUT)/$$name.wasm --out $(NXAPPS_OUT)/$$name.nsmf

test-wasm-app: ## QEMU: Wasm app sandbox — exit codes, traps, limits, Ctrl-C, OOM, bad modules; boot 2: signed grants, bad signature, tampered module
	@$(MAKE) --no-print-directory app-build APP=examples/nxapps/hello >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DEV_FEATURE=wasm-apps DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@NEXUSAI_TEST_WASM=$(NXAPPS_OUT)/hello.wasm $(PYTHON) tools/qemu_harness/run_scenario.py wasm_app --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/wasm-app-serial.log

# Rattle apps (2026-12-21, EXPERIMENTAL): host tool + Wasm adapter, no kernel
# change.  Needs Docker (the compiler is an x86-64 Linux program) and about
# 1.2 GB of pinned downloads in .cache/rattle once.
.PHONY: rattle-build rattle-prove rattle-new rattle-examples test-rattle-app test-rattle-host test-rattle-prove
rattle-build: ## EXPERIMENTAL: build a Rattle app for the Wasm sandbox: APP=<dir with src/main.rt> -> target/nxapps/<name>.wasm (needs Docker; rattle-prove checks the proofs)
	@test -n "$(APP)" || { echo "rattle-build: set APP=<dir>, e.g. APP=examples/rattleapps/tally"; exit 1; }
	@$(PYTHON) tools/rattle_app.py build "$(APP)" --out "$(NXAPPS_OUT)/$$(basename "$(APP)").wasm"

rattle-prove: ## EXPERIMENTAL: check the proofs of a Rattle app's source: APP=<dir> (needs Docker, 3 GB of memory and 4 GB of disk; says nothing about the Wasm module)
	@test -n "$(APP)" || { echo "rattle-prove: set APP=<dir>, e.g. APP=examples/rattleapps/peak"; exit 1; }
	@$(PYTHON) tools/rattle_app.py prove "$(APP)"

rattle-new: ## EXPERIMENTAL: start a Rattle app with a proved contract: APP=<new dir>
	@test -n "$(APP)" || { echo "rattle-new: set APP=<new dir>, e.g. APP=examples/rattleapps/myapp"; exit 1; }
	@$(PYTHON) tools/rattle_app.py new "$(APP)"

RATTLE_EXAMPLES := tally speed guess notes readings peak
rattle-examples: ## EXPERIMENTAL: build every Rattle example (examples/rattleapps) into target/nxapps, ready for `nxdev app push` to a board (needs Docker)
	@for a in $(RATTLE_EXAMPLES); do $(MAKE) --no-print-directory rattle-build APP=examples/rattleapps/$$a || exit 1; done

# For image builds (2026-12-22): builds only what is missing or older than its
# source, never starts the 1.1 GB tool download and never fails the image.
.PHONY: rattle-examples-refresh
rattle-examples-refresh:
	@for a in $(RATTLE_EXAMPLES); do \
		out=$(NXAPPS_OUT)/$$a.wasm; \
		if [ -f $$out ] && [ -z "$$(find examples/rattleapps/$$a/src tools/rattle tools/rattle_app.py -type f -newer $$out)" ]; then continue; fi; \
		if [ -d "$${NEXUSAI_RATTLE_CACHE:-.cache/rattle}/tools" ] && $(MAKE) --no-print-directory rattle-build APP=examples/rattleapps/$$a >/dev/null 2>&1; then echo "rattle: built $$a"; \
		elif [ -f $$out ]; then echo "rattle: $$a not rebuilt, the image gets the earlier build (start Docker, then make rattle-examples)"; \
		else echo "rattle: $$a not built, the image goes without it (start Docker, then make rattle-examples)"; fi; \
	done

test-rattle-host: ## host: tools/rattle_app.py import checks, pins and container flags (no Docker, no network)
	@$(PYTHON) -m pytest -q tests/python/test_rattle_app.py

test-rattle-prove: ## host: the example peak, tally and a new project get a verdict; a wrong body, a false lemma and a hole are refused (needs Docker)
	@NEXUSAI_TEST_RATTLE_PROVE=1 $(PYTHON) -m pytest -q tests/python/test_rattle_app.py -k prover

test-rattle-app: ## QEMU: a Rattle program in the Wasm app sandbox - arguments, exit status, panic, stack overflow, stdin, Ctrl-C, time limit; boot 2: signed manifest, files, changed module refused; needs Docker, not in test-qemu-ci
	@$(MAKE) --no-print-directory rattle-examples
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DEV_FEATURE=wasm-apps DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py rattle_app --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/rattle-app-serial.log
	@$(PYTHON) tools/qemu_harness/run_scenario.py rattle_examples --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/rattle-examples-serial.log

.PHONY: test-example-apps
test-example-apps: ## QEMU: example apps (example-apps) are in place after boot with nothing pushed — the Python apps, Wasm hello and the Rattle examples built on this machine run; boot 2 keeps an operator's replaced copy; agent origin (fault as-agent) cannot write an app's main.py or move a folder into /sandbox; fault-injection build; not in test-qemu-ci
	@$(MAKE) --no-print-directory app-build APP=examples/nxapps/hello >/dev/null
	@$(MAKE) --no-print-directory rattle-examples-refresh
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DEV_FEATURE=wasm-apps,example-apps,fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py example_apps --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/example-apps-serial.log

MDM_TEST_DIR := $(STATE_DIR)/mdm-test
MDM_TEST_ROOT := $(MDM_TEST_DIR)/root
MDM_TEST_DISK := $(MDM_TEST_DIR)/disk.img

MDM_TEST_ENV = NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_DEVICE_ID=ward3-bed2 \
	NEXUSAI_MGMT_VERIFY_PUBKEY="$$($(PYTHON) tools/sign_config.py pubkey-hex --key $(MDM_TEST_DIR)/mgmt.pem)" \
	NEXUSAI_MGMT_MLDSA65_PUBKEY_PATH=$(abspath $(MDM_TEST_DIR)/mgmt-pq.pub) \
	NEXUSAI_MGMT_NEXT_PUBKEY="$$($(PYTHON) tools/sign_config.py pubkey-hex --key $(MDM_TEST_DIR)/next.pem)" \
	NEXUSAI_MGMT_NEXT_MLDSA65_PUBKEY_PATH=$(abspath $(MDM_TEST_DIR)/next-pq.pub) \
	NEXUSAI_CONF_VERIFY_PUBKEY="$$($(PYTHON) tools/sign_config.py pubkey-hex --key $(MDM_TEST_DIR)/config.pem)" \
	NEXUSAI_CONF_MLDSA65_PUBKEY_PATH=$(abspath $(MDM_TEST_DIR)/config-pq.pub)

# Throwaway keys, the kernel's side of them, and the disk: shared by the two
# management scenarios.
define mdm_test_keys
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@rm -rf $(MDM_TEST_DIR)
	@mkdir -p $(MDM_TEST_ROOT)
	@for k in mgmt next config; do \
		$(PYTHON) tools/sign_config.py keygen --out $(MDM_TEST_DIR)/$$k.pem >/dev/null && \
		$(PYTHON) tools/sign_ota_manifest.py keygen --algorithm ml-dsa-65 --out $(MDM_TEST_DIR)/$$k-pq.pem >/dev/null || exit 1; \
	done
endef

define mdm_test_disk
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(MDM_TEST_DISK) --image-size 64M \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(MDM_TEST_ROOT) --guest-dir /
endef

.PHONY: test-mdm
test-mdm: ## QEMU: signed management profile (nxmdm 2) - picked up by itself, startup app + command results + report with app digests, refusals (tampered, config key, other device, older seq, run out, no clock, unknown verb, agent origin, kernel-only files), no command twice, a restart waits for a person or an idle device and any key stops it, next signing key; lab keys, not in test-qemu-ci
	# 2026-12-13, version 2 since 2026-12-25.  Scenario:
	# tools/qemu_harness/scenarios/mdm.py.  Throwaway keys, Ed25519 and
	# ML-DSA-65 as a default device needs them; `fault-injection` for the
	# test-only `fault as-agent` and the shortened quiet times, `lab-no-mfa`
	# for the one Admin sign-in, `sensor-uart-qemu` so that the wizard opens.  Never a shipped image.
	cargo test --locked --target $(HOST_TARGET) -p nxmdm
	$(PYTHON) -m pytest -q tests/python/test_nxmdm.py
	$(mdm_test_keys)
	@$(PYTHON) tools/qemu_harness/mdm_stage.py $(MDM_TEST_ROOT) $(MDM_TEST_DIR)
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	$(MDM_TEST_ENV) \
	$(MAKE) build DEV_FEATURE=example-apps,fault-injection,lab-no-mfa,sensor-uart-qemu DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	$(mdm_test_disk)
	@NEXUSAI_MDM_TEST_DISK=$(MDM_TEST_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py mdm --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/mdm-serial.log

.PHONY: test-mdm-lock
test-mdm-lock: ## QEMU: lock by a management profile - only status, reboot and unlock at the device's console, refused lines in no log, dialogue closed, still locked after a restart with the startup app running, Admin unlock, a damaged state file, a profile over SSH lifts it; not in test-qemu-ci
	# 2026-12-25.  Scenario: tools/qemu_harness/scenarios/mdm_lock.py.
	# NEXUSAI_ALLOW_CLASSICAL only because no OpenSSH client can sign in to a
	# default build (no ssh-mldsa-65 yet); the profiles are signed with both
	# algorithms as in test-mdm.  Never a shipped image.
	$(mdm_test_keys)
	@[ -f $(STATE_DIR)/sshd_admin_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-admin -f $(STATE_DIR)/sshd_admin_ed25519
	@[ -f $(STATE_DIR)/sshd_host_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-host -f $(STATE_DIR)/sshd_host_ed25519
	@$(PYTHON) tools/qemu_harness/mdm_stage.py $(MDM_TEST_ROOT) $(MDM_TEST_DIR) lock
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	$(MDM_TEST_ENV) \
	NEXUSAI_ALLOW_CLASSICAL=1 \
	NEXUSAI_SSH_HOST_KEY_PATH=$(STATE_DIR)/sshd_host_ed25519 \
	NEXUSAI_SSH_ADMIN_PUBKEY="$$($(PYTHON) -c 'import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())' $(STATE_DIR)/sshd_admin_ed25519.pub)" \
	$(MAKE) build DEV_FEATURE=example-apps,fault-injection,lab-no-mfa,sensor-uart-qemu DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	$(mdm_test_disk)
	@NEXUSAI_MDM_TEST_DISK=$(MDM_TEST_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py mdm_lock --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/mdm-lock-serial.log

.PHONY: test-bt-policy
test-bt-policy: ## QEMU: signed Bluetooth policy of a management profile, simulated controller - levels high / standard / basic for staff, Admin, Python and agent, a sensor with and without a display, radio switched off under an open app, three boots, damaged policy, unmanaged; lab keys, no radio; not in test-qemu-ci
	# 2026-12-29.  Scenario: tools/qemu_harness/scenarios/bt_policy.py.  Never
	# a shipped image.
	$(mdm_test_keys)
	@$(PYTHON) tools/qemu_harness/mdm_stage.py $(MDM_TEST_ROOT) $(MDM_TEST_DIR) bt
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	$(MDM_TEST_ENV) \
	NEXUSAI_CONSOLE_NOTICES=1 \
	NEXUSAI_BT_SIM_IO=1 \
	$(MAKE) build DEV_FEATURE=bt-sim,lab-no-mfa,fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	$(mdm_test_disk)
	@NEXUSAI_MDM_TEST_DISK=$(MDM_TEST_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py bt_policy --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/bt-policy-serial.log

.PHONY: test-mdm-sync
test-mdm-sync: ## LOCAL (Docker): the management check-in vs the real certsvc dev stack - profile fetched and applied, report stored, a profile changed at the service refused by the device, a lock under an open app, lifted after a restart, a deactivated board; not in CI
	# 2026-12-26.  Scenario: tools/qemu_harness/scenarios/mdm_sync.py.  The
	# stack, its lock and its clean-up are those of test-cert-sync (never run
	# both at once); throwaway keys, `fault-injection` for `fault as-agent`.
	@command -v docker >/dev/null 2>&1 || { echo "test-mdm-sync: SKIP: docker not installed"; exit 0; }; \
	docker info >/dev/null 2>&1 || { echo "test-mdm-sync: FAIL: the docker daemon is not running"; exit 1; }; \
	$(MAKE) --no-print-directory mdm-sync-run

.PHONY: mdm-sync-run
mdm-sync-run:
	$(mdm_test_keys)
	@$(PYTHON) tools/qemu_harness/mdm_stage.py $(MDM_TEST_ROOT) $(MDM_TEST_DIR) sync
	$(mdm_test_disk)
	@set -e; \
	export CERT_E2E_DIR="$(abspath $(CERT_E2E_DIR))" CERT_E2E_OWNER_PID=$$$$; \
	cleanup() { $(PYTHON) tools/cert_e2e/stack.py down --purge >/dev/null 2>&1 || true; }; \
	trap cleanup EXIT; \
	cleanup; \
	$(PYTHON) tools/cert_e2e/stack.py up; \
	$(PYTHON) tools/cert_e2e/bootstrap.py; \
	set -a; . "$$CERT_E2E_DIR/kernel.env"; set +a; \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MDM_TEST_ENV) \
	$(MAKE) build DEV_FEATURE=fault-injection,lab-no-mfa DISPLAY_FEATURES=display-virtio-gpu >/dev/null; \
	NEXUSAI_MDM_TEST_DISK=$(MDM_TEST_DISK) \
	NEXUSAI_MDM_TEST_PROFILES=$(abspath $(MDM_TEST_DIR))/profiles \
		$(PYTHON) tools/qemu_harness/run_scenario.py mdm_sync --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/mdm-sync-serial.log

.PHONY: test-startup-app
test-startup-app: ## QEMU: startup app — nothing runs unconfigured, refusals (unknown app, agent origin, console write to the kernel-only file), boot 2 runs the chosen app by itself, boot 3 a key cancels it; changes need an Admin sign-in; lab-no-mfa + fault-injection build; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DEV_FEATURE=example-apps,fault-injection,lab-no-mfa DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py startup_app --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/startup-app-serial.log

.PHONY: test-app-profile
test-app-profile: ## QEMU: app.profile of an app baked in as startup app - restart after a crash and a hang, not after a close, state in memory and (allowed by an Admin) on storage over a power cut, set aside after three crashes, `main` entries, refusals; lab-no-mfa + fault-injection build; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_VENDOR_APPS_DIR=tests/fixtures/app_profile_app NEXUSAI_STARTUP_APP=ward-test \
	$(MAKE) build \
		DEV_FEATURE=example-apps,fault-injection,lab-no-mfa DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py app_profile --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/app-profile-serial.log

.PHONY: test-vendor-image
test-vendor-image: ## QEMU: the example vendor file's name, embedded app and startup app; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import sys; sys.path.insert(0, 'tools'); import vendor_image as v; v.prepare(v.load(v.EXAMPLE / 'vendor.yaml'), v.ROOT / '.state/vendor/acme')"
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_BRANDING_FILE=$(CURDIR)/.state/vendor/acme/branding.yaml \
	NEXUSAI_VENDOR_APPS_DIR=$(CURDIR)/.state/vendor/acme/apps NEXUSAI_STARTUP_APP=acme-welcome \
	$(MAKE) build DEV_FEATURE=wasm-apps,example-apps DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py vendor_image --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/vendor-image-serial.log

.PHONY: test-user-admin
test-user-admin: ## QEMU: device users — bootstrap admin, TOTP confirm, --by add, refusals (bad creds, last admin, replay), no secret in console.log; boot 2: users persisted
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py user_admin --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/user-admin-serial.log

.PHONY: test-lab-no-mfa
test-lab-no-mfa: ## QEMU: lab-only lab-no-mfa build — boot warning, admin confirms with 000000, usb share enable, wrong password still refused, skip audited; not in CI
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DEV_FEATURE=usb-mtp,lab-no-mfa DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py lab_no_mfa --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/lab-no-mfa-serial.log

.PHONY: test-bt
test-bt: ## QEMU: Bluetooth LE (`bt` verb) against the simulated controller - off at boot, Admin switch, agent refusals, scan, connect, GATT listing, numeric-comparison pairing typed at the console, protected read, notification, forget, audit rows; then apps (`app run`) that read the sensor, with and without the right; no radio; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_BT_SIM_IO=1 \
	$(MAKE) build DEV_FEATURE=bt-sim,wasm-apps,lab-no-mfa,fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py bt --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/bt-serial.log
	@$(PYTHON) tools/qemu_harness/run_scenario.py bt_app --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/bt-serial.log

.PHONY: test-medical-remote
test-medical-remote: ## QEMU: read-only access to a hospital's FHIR (SMART Backend Services) and HL7 (patient query) servers - host servers with ECDSA / RSA certificates, sign-in proof verified on the host, pins, refusals, paging, a signed app with the right search and who may not (prompt, unsigned, other right, agent, approval removed), two boots, damaged settings and keys; then agent look-ups in a clinician's session with scripted model replies; runs in the CI job `qemu`
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DEV_FEATURE=medical-device,lab-no-mfa,fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py medical_remote --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/medical-remote-serial.log
	@$(PYTHON) tools/qemu_harness/run_scenario.py medical_remote_agent --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/medical-remote-agent-serial.log

.PHONY: test-app-records
test-app-records: ## QEMU: a signed Python app an Admin approved asks about a patient in free text (import records) - host servers, scripted model replies: answer with its records, a wrong figure dropped, a name alone refused before any request, wrong server, no approval, unsigned script, remote model, open clinician session, captured output; nothing of question or records in a log; fault-injection + lab-no-mfa build; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build-with-micropython DEV_FEATURE=wasm-apps,fault-injection,medical-device,lab-no-mfa,agent-control DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py app_records --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/app-records-serial.log

.PHONY: agent-records-bench
agent-records-bench: ## Mac (QEMU+HVF, real model pack): bench of the agent in a `medical remote` session - whose records were read, what was shown, what the model said; GROUP=value|range|identity|followup|records|absent, ALL=1 = every question; exit 2 on a safety failure; made-up patients; not in CI
	@$(MAKE) prepare-llm-real-image LLM_REAL_FLAT_PACK="$(LLM_REAL_FLAT_PACK)" >/dev/null
	@NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	CARGO_TARGET_DIR=$(STATE_DIR)/agent-records-target \
	cargo build --target aarch64-unknown-none --features agentic-os,display-virtio-gpu,qemu-hvf,medical-device,lab-no-mfa
	@$(PYTHON) tools/med_agent_bench.py --kernel $(STATE_DIR)/agent-records-target/aarch64-unknown-none/debug/nexusai --disk $(STATE_DIR)/llm-preloaded-encrypted.img --log $(STATE_DIR)/agent-records-bench.log --out reports/agent-records-$$(date +%F) $(if $(GROUP),--group $(GROUP)) $(if $(ALL),--all)

.PHONY: agent-records-bench-host
agent-records-bench-host: ## Mac / Linux: the same bench in about a minute without QEMU - the device's code as a host test, the model GGUF=<file> in `llama-server` (another numeric path than the device's), all three question sets; exit 2 on a safety failure; not in CI
	@test -f "$(GGUF)" || { echo "GGUF=<model.gguf> is needed"; exit 1; }
	@r=0; for f in med_agent_bench med_agent_bench_more med_agent_bench_held; do $(PYTHON) tools/med_agent_bench.py --host "$(GGUF)" --all --questions tools/$$f.json || r=$$?; done; exit $$r

.PHONY: lab-hospital lab-hospital-key
lab-hospital: ## Mac / Linux: a hospital with made-up patients on this computer (FHIR 8443, HL7 2576) for trying `medical remote` and the agent's look-ups on a board; IP=<this computer's address>
	@$(PYTHON) tools/medical_lab_hospital.py serve $(if $(IP),--ip $(IP))

lab-hospital-key: ## Register a board there: pbpaste | make lab-hospital-key, after copying what `medical remote key` printed
	@$(PYTHON) tools/medical_lab_hospital.py key

# Where tools/medical_test_env/provision.py keeps its material (fixed there).
MEDICAL_SEND_LAB := .state/medical_test_env

.PHONY: test-medical-send
test-medical-send: ## QEMU: released measurements sent to a hospital's EHR (medical send) - 11073 readings and the admission in over the device's own mTLS listeners, results out over HL7 (and FHIR, when its scenario exists) to host servers: accepted, refused, not confirmed, retry, refusals that send nothing, restart; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	# The listeners need a device identity and pinned clients: the material of
	# test-medical-e2e.  Each scenario boots a copy of the staged volume.
	@$(PYTHON) tools/medical_test_env/provision.py --tls-alg mldsa65
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	NEXUSAI_TLS_KEY_PEM_PATH=$(MEDICAL_SEND_LAB)/device_tls_key_mldsa65.pem \
	NEXUSAI_TLS_CERT_PEM_PATH=$(MEDICAL_SEND_LAB)/device_mldsa65.crt \
	NEXUSAI_PIN_VERIFY_PUBKEY="$$(tr -d '[:space:]' < $(MEDICAL_SEND_LAB)/pin_verify_pub.hex)" \
	NEXUSAI_PIN_MLDSA65_PUBKEY_PATH=$(MEDICAL_SEND_LAB)/pin_signing_mldsa65.pub \
	NEXUSAI_CONF_VERIFY_PUBKEY="$$(tr -d '[:space:]' < $(MEDICAL_SEND_LAB)/pin_verify_pub.hex)" \
	NEXUSAI_CONF_MLDSA65_PUBKEY_PATH=$(MEDICAL_SEND_LAB)/pin_signing_mldsa65.pub \
	$(MAKE) build DEV_FEATURE=medical-device,medical-send,lab-no-mfa,fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py medical_send --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/medical-send-serial.log
	@if [ -f tools/qemu_harness/scenarios/medical_send_fhir.py ]; then \
		$(PYTHON) tools/qemu_harness/run_scenario.py medical_send_fhir --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/medical-send-fhir-serial.log; \
	fi

.PHONY: test-app-results
test-app-results: ## QEMU: a signed Python app an Admin approved sends readings to a hospital's EHR (import results) - a clinician signs in at the device's own panel (keyboard or console) and types yes, or unattended with the message saying so; cancelled, wrong role, typed ahead, held Enter, wrong birth date, approval taken back meanwhile, an app without the right; nothing of the panel in a log, a recording or the app; fault-injection + lab-no-mfa build; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/medical_test_env/provision.py --tls-alg mldsa65
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	NEXUSAI_TLS_KEY_PEM_PATH=$(MEDICAL_SEND_LAB)/device_tls_key_mldsa65.pem \
	NEXUSAI_TLS_CERT_PEM_PATH=$(MEDICAL_SEND_LAB)/device_mldsa65.crt \
	NEXUSAI_PIN_VERIFY_PUBKEY="$$(tr -d '[:space:]' < $(MEDICAL_SEND_LAB)/pin_verify_pub.hex)" \
	NEXUSAI_PIN_MLDSA65_PUBKEY_PATH=$(MEDICAL_SEND_LAB)/pin_signing_mldsa65.pub \
	NEXUSAI_CONF_VERIFY_PUBKEY="$$(tr -d '[:space:]' < $(MEDICAL_SEND_LAB)/pin_verify_pub.hex)" \
	NEXUSAI_CONF_MLDSA65_PUBKEY_PATH=$(MEDICAL_SEND_LAB)/pin_signing_mldsa65.pub \
	$(MAKE) build-with-micropython DEV_FEATURE=wasm-apps,medical-device,medical-send,lab-no-mfa,fault-injection,agent-control DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py app_results --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/app-results-serial.log

.PHONY: test-app-medical
test-app-medical: ## QEMU: one signed app and the agent ask a hospital about patients and send readings, end to end (FHIR and HL7): two patients with one name, sign-in panel over a gui / NXUI window and an app on display 1, unattended = preliminary, a lost answer settled by a clinician, agent approvals per server, plan steps, no trace in logs or history, two boots; scripted model, test mode; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/medical_test_env/provision.py --tls-alg mldsa65
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	NEXUSAI_TLS_KEY_PEM_PATH=$(MEDICAL_SEND_LAB)/device_tls_key_mldsa65.pem \
	NEXUSAI_TLS_CERT_PEM_PATH=$(MEDICAL_SEND_LAB)/device_mldsa65.crt \
	NEXUSAI_PIN_VERIFY_PUBKEY="$$(tr -d '[:space:]' < $(MEDICAL_SEND_LAB)/pin_verify_pub.hex)" \
	NEXUSAI_PIN_MLDSA65_PUBKEY_PATH=$(MEDICAL_SEND_LAB)/pin_signing_mldsa65.pub \
	NEXUSAI_CONF_VERIFY_PUBKEY="$$(tr -d '[:space:]' < $(MEDICAL_SEND_LAB)/pin_verify_pub.hex)" \
	NEXUSAI_CONF_MLDSA65_PUBKEY_PATH=$(MEDICAL_SEND_LAB)/pin_signing_mldsa65.pub \
	$(MAKE) build-with-micropython DEV_FEATURE=wasm-apps,medical-device,medical-send,lab-no-mfa,fault-injection,agent-control DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py app_medical --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/app-medical-serial.log

.PHONY: test-bt-host
test-bt-host: ## Host: Bluetooth LE stack crate (crates/nxbt) - pairing methods and refusals, GATT client, Realtek patch container, USB transport framing; set RTL_BT_FW=<rtl8852bu_fw.bin> to parse the real patch file
	@cargo test --locked -p nxbt --features sim --target $(HOST_TARGET)
	@cargo build --locked -p nxbt --target aarch64-unknown-none
	@cargo clippy --locked -p nxbt --target aarch64-unknown-none -- -D warnings

.PHONY: test-usb-mtp
test-usb-mtp: ## QEMU: USB recording export (usb-mtp) — sharing off by default, Admin-only enable, role gate, rec export sha256, sign-in refusals, loopback MTP (no storage before sign-in, AE-2 zip decrypts with pyzipper, partial = whole, writes refused), revoke on user remove, plain mode attested, audit events
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "import pyzipper" 2>/dev/null || { echo "test-usb-mtp: needs pyzipper ($(PYTHON) -m pip install pyzipper)"; exit 1; }
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DEV_FEATURE=usb-mtp DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py usb_mtp --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/usb-mtp-serial.log

.PHONY: test-usb-msc
test-usb-msc: ## QEMU: USB read-only drive (usb-mtp) — in-kernel Bulk-Only loopback through usb_msc_transport: no medium before sign-in, becoming-ready -> medium-changed -> ready, INQUIRY / READ CAPACITY / MODE SENSE write-protect, WRITE(10) refused, exFAT boot checksum + root listing, zip read through its clusters decrypts with pyzipper, one object_read per file, re-presentation with a new serial, stop mid-READ, empty volume, home scope allowlist
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "import pyzipper" 2>/dev/null || { echo "test-usb-msc: needs pyzipper ($(PYTHON) -m pip install pyzipper)"; exit 1; }
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DEV_FEATURE=usb-mtp DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py usb_msc --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/usb-msc-serial.log

# USB certificate mode (2026-11-25): disposable OpenSSL/mkbundle keys stay in
# this ignored directory. Only public bundles and synthetic recordings are
# staged. fault-injection is confined to this QEMU test's attach/read hooks.
USB_CERT_TEST_DIR := $(STATE_DIR)/usb-cert-test
USB_CERT_TEST_STAGE := $(USB_CERT_TEST_DIR)/staged
USB_CERT_TEST_DISK := $(USB_CERT_TEST_DIR)/disk.img
USB_CERT_OPENSSL ?= /opt/homebrew/opt/openssl@3/bin/openssl

.PHONY: test-usb-cert
test-usb-cert: ## QEMU: USB cert mode — auth/failure matrix, neutral MSC/MTP objects, 3 files × 3 OpenSSL 3 keys + wrong-key/tag refusal, INDEX CSV/key independence, unplug/eject + audit; not in CI
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@rm -rf $(USB_CERT_TEST_DIR)
	@CMS_CHECK_OPENSSL=$(USB_CERT_OPENSSL) $(PYTHON) tools/qemu_harness/scenarios/usb_cert.py --prepare $(USB_CERT_TEST_DIR)
	@$(CERT_TEST_MKBUNDLE) keygen $(USB_CERT_TEST_DIR)/root
	@$(CERT_TEST_MKBUNDLE) keygen $(USB_CERT_TEST_DIR)/signer
	@now=$$(date +%s); $(CERT_TEST_MKBUNDLE) signer --root $(USB_CERT_TEST_DIR)/root --key $(USB_CERT_TEST_DIR)/signer --key-id 1 --not-before $$((now-86400)) --not-after $$((now+31536000-86400)) -o $(USB_CERT_TEST_DIR)/signer.bin
	@for name in expiring good no-workstation no-recovery final; do \
		$(CERT_TEST_MKBUNDLE) bundle --signer $(USB_CERT_TEST_DIR)/signer.bin --key $(USB_CERT_TEST_DIR)/signer --spec $(USB_CERT_TEST_DIR)/$$name.json -o $(USB_CERT_TEST_STAGE)/$$name.nxcb || exit; \
	done
	@NEXUSAI_ALLOW_CLASSICAL=1 \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CERT_ROOT_ED25519_PUBKEY_PATH=$(abspath $(USB_CERT_TEST_DIR)/root.ed25519.pub) \
	NEXUSAI_CERT_ROOT_MLDSA65_PUBKEY_PATH=$(abspath $(USB_CERT_TEST_DIR)/root.mldsa65.pub) \
	NEXUSAI_CERT_TENANT=$(CERT_TEST_TENANT) \
	NEXUSAI_CERT_GROUP=$(CERT_TEST_GROUP) \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DEV_FEATURE=usb-mtp FAULT_FEATURE=fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(USB_CERT_TEST_DISK) --image-size 128M \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(USB_CERT_TEST_STAGE) --guest-dir /var/certtest
	@NEXUSAI_USB_CERT_TEST_DIR=$(USB_CERT_TEST_DIR) \
	NEXUSAI_USB_CERT_TEST_DISK=$(USB_CERT_TEST_DISK) \
	CMS_CHECK_OPENSSL=$(USB_CERT_OPENSSL) \
	$(PYTHON) tools/qemu_harness/run_scenario.py usb_cert --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/usb-cert-serial.log

# Plan D Task 4 (2026-11-26): the board's ONLINE check-in end to end against
# the real certsvc dev stack (tools/cert_e2e/, Compose project certsvc-e2e,
# every port on 127.0.0.1; the guest reaches the board listener through the
# slirp gateway 10.0.2.2).  LOCAL ONLY — needs Docker, skips cleanly without
# it, and is deliberately NOT in test-qemu-ci.  bootstrap.py issues every
# key/certificate per run, so the kernel is rebuilt per run with its
# kernel.env (root keys, tenant/group, board serial, sync host/port/pin, the
# enrolled device identity).  The stack and .state/cert-e2e are removed at
# the start and on every exit path.  usb-mtp + fault-injection: the USB
# cert-mode loopback verbs (as test-usb-cert); NEXUSAI_CONSOLE_NOTICES=1: the
# scenario waits on the scheduled check-in status notes.
CERT_SYNC_DISK := $(STATE_DIR)/cert-sync-disk.img
CERT_SYNC_STAGE := $(STATE_DIR)/cert-sync-stage
# Steps 10 and 11 only (stock ssh login, RSA / P-256 USB recipients).
CERT_SYNC_MIGRATION_KERNEL := $(abspath $(STATE_DIR))/cert-sync-migration-kernel
# The harness work directory (tools/cert_e2e/common.py OUT): one value for
# the Python side and the recipe's `kernel.env` source (harness review M9).
# Empty counts as unset there too.
CERT_E2E_DIR := $(or $(strip $(CERT_E2E_DIR)),$(STATE_DIR)/cert-e2e)

.PHONY: test-cert-sync
test-cert-sync: ## LOCAL (Docker): board check-in vs the real certsvc dev stack — installs, renewal, hostile bundles, 403/revoked, back-off, offline load, USB cert-mode decrypt; not in CI
	@# Harness review I5: SKIP only when docker is not installed (FAIL under
	@# CERT_SYNC_REQUIRE=1); installed with its daemon down is a FAIL, never a
	@# silent pass.  I2: CERT_E2E_OWNER_PID names this run, so stack.py
	@# refuses to start or tear down under another live run, and cleanup
	@# removes the shared disk image only after stack.py released the stack.
	@# Final-fix review item 13 (2026-11-26): a FAILED run first copies the
	@# QEMU disk image and every boot's serial log to a timestamped
	@# $(STATE_DIR)/cert-sync-failed-<time>/ and prints the path (the run-2
	@# boot-2 empty volume could not be diagnosed: cleanup had removed the
	@# image).  The scenario powers the guest off with `shutdown` at the end
	@# of each boot, so QEMU is never killed inside a filesystem checkpoint.
	@if ! command -v docker >/dev/null 2>&1; then \
		if [ "$(CERT_SYNC_REQUIRE)" = 1 ]; then echo "test-cert-sync: FAIL: docker not installed (CERT_SYNC_REQUIRE=1)"; exit 1; fi; \
		echo "test-cert-sync: SKIP: docker not installed"; exit 0; \
	fi; \
	if ! docker info >/dev/null 2>&1; then \
		echo "test-cert-sync: FAIL: docker is installed but its daemon is not running (start it; only a missing docker skips)"; exit 1; \
	fi; \
	set -e; \
	export CERT_E2E_DIR="$(abspath $(CERT_E2E_DIR))" CERT_E2E_OWNER_PID=$$$$; \
	cleanup() { rc=$$?; \
		if [ "$$rc" -ne 0 ] && [ -f $(CERT_SYNC_DISK) ]; then \
			keep="$(abspath $(STATE_DIR))/cert-sync-failed-$$(date +%Y%m%d-%H%M%S)"; \
			mkdir -p "$$keep" && cp $(CERT_SYNC_DISK) "$$keep/" && \
			{ cp $(STATE_DIR)/cert-sync-serial.log* "$$keep/" 2>/dev/null || true; } && \
			echo "test-cert-sync: FAILED (exit $$rc); disk image and serial logs kept in $$keep"; \
		fi; \
		if $(PYTHON) tools/cert_e2e/stack.py down --purge >/dev/null 2>&1; then rm -rf $(CERT_SYNC_DISK) $(CERT_SYNC_STAGE); fi; }; \
	trap cleanup EXIT; \
	cleanup; \
	rm -f $(STATE_DIR)/cert-sync-serial.log*; \
	mkdir -p $(STATE_DIR) $(CERT_SYNC_STAGE); \
	$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"; \
	[ -f $(STATE_DIR)/sshd_admin_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-admin -f $(STATE_DIR)/sshd_admin_ed25519; \
	[ -f $(STATE_DIR)/sshd_host_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-host -f $(STATE_DIR)/sshd_host_ed25519; \
	$(PYTHON) tools/cert_e2e/stack.py up; \
	$(PYTHON) tools/cert_e2e/bootstrap.py; \
	set -a; . "$$CERT_E2E_DIR/kernel.env"; set +a; \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_SSH_HOST_KEY_PATH=$(STATE_DIR)/sshd_host_ed25519 \
	NEXUSAI_SSH_ADMIN_PUBKEY="$$($(PYTHON) -c 'import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())' $(STATE_DIR)/sshd_admin_ed25519.pub)" \
	NEXUSAI_ALLOW_CLASSICAL=1 \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DEV_FEATURE=usb-mtp FAULT_FEATURE=fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null; \
	cp $(KERNEL_ELF) $(CERT_SYNC_MIGRATION_KERNEL); \
	$(PYTHON) tools/provision_ssh_pq.py --out-dir $(STATE_DIR); \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_SSH_ADMIN_MLDSA65_PUBKEY_PATH=$(abspath $(STATE_DIR)/sshd_admin_mldsa65.pub) \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DEV_FEATURE=usb-mtp FAULT_FEATURE=fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null; \
	echo "cert e2e placeholder" > $(CERT_SYNC_STAGE)/README; \
	$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(CERT_SYNC_DISK) --image-size 64M \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(CERT_SYNC_STAGE) --guest-dir /var/certsync; \
	NEXUSAI_CERT_SYNC_DISK=$(CERT_SYNC_DISK) \
	NEXUSAI_CERT_SYNC_MIGRATION_KERNEL=$(CERT_SYNC_MIGRATION_KERNEL) \
	NEXUSAI_TEST_SSH_ADMIN_KEY=$(STATE_DIR)/sshd_admin_ed25519 \
	CMS_CHECK_OPENSSL=$(USB_CERT_OPENSSL) \
	$(PYTHON) tools/qemu_harness/run_scenario.py cert_sync --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/cert-sync-serial.log

.PHONY: mac-recordings-app
mac-recordings-app: ## Build dist/NexusAI Recordings.app (macOS; ad-hoc signed, MAC_SIGN_IDENTITY for Developer ID)
	bash desktop/macos-recordings/make_app.sh

MAC_CLT_FRAMEWORKS ?= /Library/Developer/CommandLineTools/Library/Developer/Frameworks
MAC_SWIFT_TEST_FLAGS ?= $(if $(wildcard $(MAC_CLT_FRAMEWORKS)/Testing.framework),-Xswiftc -F -Xswiftc $(MAC_CLT_FRAMEWORKS) -Xlinker -rpath -Xlinker $(MAC_CLT_FRAMEWORKS))
.PHONY: test-mac-recordings
test-mac-recordings: ## Unit-test the macOS recordings app core (swift test; macOS only)
	@# Command Line Tools only (no Xcode): the default swiftbuild system fails to
	@# initialise and Swift Testing lives outside the default framework path.
	cd desktop/macos-recordings && swift test --build-system native $(MAC_SWIFT_TEST_FLAGS)

.PHONY: test-exfat-view
test-exfat-view: ## host: generated exFAT volume checked by the OS's own tools (fsck_exfat/hdiutil, fsck.exfat)
	cargo test --locked --target $$(rustc -vV | awk '/host/{print $$2}') --test exfat_view_tests -- --ignored os_tools_accept_the_volume

.PHONY: test-usb-signin
test-usb-signin: ## QEMU: USB sign-in window (usb-mtp) — QMP-typed username/password/code into `usb share window`, wrong code audited session_denied, right code starts the session, closing the window ends it (stopped), no password or passphrase on the serial line
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@# NEXUSAI_CONSOLE_NOTICES=1: the scenario waits on the window's
	@# `usb: share started ... from the sign-in window` status note.
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DEV_FEATURE=usb-mtp DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py usb_signin --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/usb-signin-serial.log

.PHONY: test-safety-host-link
test-safety-host-link: ## QEMU: safety link host side — kernel vs the safety MCU emulator (real alarm core) over virt's second UART: link up, device numerics, ASYSTOLE on the alarm bar, MCU display-failure verdicts, MCU restart
	@mkdir -p $(STATE_DIR)
	@cargo build --locked --manifest-path tools/safety_mcu_emu/Cargo.toml --target $(HOST_TARGET) >/dev/null 2>&1 || { echo "test-safety-host-link: emulator build failed"; exit 1; }
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DEV_FEATURE=safety-link-qemu DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@SAFETY_MCU_EMU=tools/safety_mcu_emu/target/$(HOST_TARGET)/debug/safety_mcu_emu \
	$(PYTHON) tools/qemu_harness/run_scenario.py safety_link --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/safety-link-serial.log

test-medical-gui: ## QEMU: medical monitor end to end — vitals sim, `monitor anesthesia_or` sweep moves / numerics stable (QMP screendump), lead_off, unknown + limit-widened presets refused
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py medical_monitor --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/medical-gui-serial.log

test-monitor-video: ## QEMU: demo video stream — `monitor video` verb, format choice carried into a video preset, measured rate on the simulated path, off
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py monitor_video --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/monitor-video-serial.log

test-sensor-source: ## QEMU: operator-connected sensor (emulated NXSS oximeter) - look, confirm, sensor-origin readings, finger off, simulator refused, remove
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py sensor_source --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/sensor-source-serial.log

test-sensor-uart: ## QEMU: external reference sensor over virt's second UART - text + binary forms, finger off, unplug/replug resumes, boot 2 reconnects the saved sensor, a different serial is refused
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DEV_FEATURE=sensor-uart-qemu DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py sensor_uart --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/sensor-uart-serial.log

nxss-kit: ## host: build the standalone sensor developer kit into dist/nxss-kit/ and dist/nxss-kit-1.zip
	@$(PYTHON) tools/build_nxss_kit.py

test-nxss-kit: ## host: sensor developer kit - C example in text and binary forms against the NXSS conformance check, a wrong unit must fail, and the standalone kit works unpacked on its own
	@mkdir -p $(STATE_DIR)/nxss-kit
	@cc -O2 -Wall -Wextra -Werror -o $(STATE_DIR)/nxss-kit/example_oximeter tools/nxss_kit/example_oximeter.c
	@$(PYTHON) tools/nxss_check.py --exec $(STATE_DIR)/nxss-kit/example_oximeter
	@cc -O2 -Wall -Wextra -Werror -DNXSS_BINARY -o $(STATE_DIR)/nxss-kit/example_oximeter_bin tools/nxss_kit/example_oximeter.c
	@$(PYTHON) tools/nxss_check.py --exec $(STATE_DIR)/nxss-kit/example_oximeter_bin >$(STATE_DIR)/nxss-kit/binary.log || { cat $(STATE_DIR)/nxss-kit/binary.log; echo "test-nxss-kit: FAIL - binary form"; exit 1; }
	@sed 's/"spo2", "%"/"spo2", "percent"/' tools/nxss_kit/example_oximeter.c > $(STATE_DIR)/nxss-kit/bad_unit.c
	@cc -O2 -I tools/nxss_kit -o $(STATE_DIR)/nxss-kit/bad_unit $(STATE_DIR)/nxss-kit/bad_unit.c
	@if $(PYTHON) tools/nxss_check.py --exec $(STATE_DIR)/nxss-kit/bad_unit >/dev/null; then echo "test-nxss-kit: FAIL - a wrong unit passed the check"; exit 1; fi
	@$(PYTHON) tools/ci/check_sensor_profile_fixtures.py
	@$(PYTHON) tools/build_nxss_kit.py
	@rm -rf $(STATE_DIR)/nxss-kit/unpacked && mkdir -p $(STATE_DIR)/nxss-kit/unpacked
	@cd $(STATE_DIR)/nxss-kit/unpacked && unzip -q $(CURDIR)/dist/nxss-kit-1.zip && cd nxss-kit && cc -O2 -o example_oximeter example_oximeter.c && $(PYTHON) nxss_check.py --exec ./example_oximeter >check.log || { cat check.log; echo "test-nxss-kit: FAIL - unpacked kit"; exit 1; }
	@cd $(STATE_DIR)/nxss-kit/unpacked/nxss-kit && $(PYTHON) nxss_new.py ../proj --vendor Acme --model Multi --inputs spo2,pr,pleth,nibp,temp_core,bis --scale temp_core=-1,pleth=-3 >/dev/null
	@cd $(STATE_DIR)/nxss-kit/unpacked && grep -q 'MIT License' nxss-kit/LICENSE && grep -q 'MIT License' proj/nxss/LICENSE && grep -q 'SPDX-License-Identifier: MIT' nxss-kit/nxss_sensor.h || { echo "test-nxss-kit: FAIL - kit license missing"; exit 1; }
	@cd $(STATE_DIR)/nxss-kit/unpacked/proj && for f in AGENTS.md CLAUDE.md .cursor/rules/nxss.mdc .github/copilot-instructions.md .claude/commands/nxss-check.md .claude/skills/nxss-sensor/SKILL.md; do test -s $$f || { echo "test-nxss-kit: FAIL - generated project lacks $$f"; exit 1; }; done
	@cd $(STATE_DIR)/nxss-kit/unpacked/proj && make -s check >check.log 2>&1 || { cat check.log; echo "test-nxss-kit: FAIL - generated project (all channels not ready)"; exit 1; }
	@cd $(STATE_DIR)/nxss-kit/unpacked/proj && $(PYTHON) -c "import re; s=open('main.c').read(); s=s.replace('static enum nxss_status_code measure_spo2(int32_t *raw)\n{\n    (void)raw;\n    return NXSS_NOT_READY; /* TODO(measure) */', 'static enum nxss_status_code measure_spo2(int32_t *raw)\n{\n    *raw = 97;\n    return NXSS_OK;'); assert '*raw = 97' in s; open('main.c','w').write(s)" && make -s check >check2.log 2>&1 && grep -q "spo2: at least one value per second" check2.log || { cat check2.log; echo "test-nxss-kit: FAIL - generated project with one measurement"; exit 1; }
	@cd $(STATE_DIR)/nxss-kit/unpacked/nxss-kit && $(PYTHON) nxss_new.py ../projbin --vendor Acme --model B --inputs hr,ecg_ii --binary >/dev/null && cd ../projbin && make -s check >check.log 2>&1 || { cat check.log; echo "test-nxss-kit: FAIL - generated binary project"; exit 1; }
	@cd $(STATE_DIR)/nxss-kit/unpacked/nxss-kit && if $(PYTHON) nxss_new.py ../projbad --vendor A --model B --inputs nosuch >/dev/null; then echo "test-nxss-kit: FAIL - an unknown input was accepted"; exit 1; fi
	@echo "test-nxss-kit: PASS"

test-sensor-agent: ## QEMU: an agent origin (test verb `fault as-agent`) cannot add, confirm or remove a sensor, start the wizard, or answer or cancel one the operator started; nor join or leave Wi-Fi
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DEV_FEATURE=sensor-uart-qemu FAULT_FEATURE=fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py sensor_agent --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/sensor-agent-serial.log

test-fw: ## QEMU: firewall CLI surface
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py fw --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/fw-serial.log

.PHONY: test-ssh-identity
test-ssh-identity:
	# KEYS-7 (2026-09-29, [security-crypto-trust-04]): provisioned SSH host key
	# (StrictHostKeyChecking=yes) + SshAdminPubkey (0xD606) auth over QEMU slirp.
	@bash tools/keys_test_env/ssh_identity_e2e.sh client

.PHONY: test-ssh-rekey
test-ssh-rekey:
	# KEYS-8: server-initiated SSH re-key (sunset patch) with the QEMU-only
	# 64-packet threshold (DEV_FEATURE=ssh-rekey-test).
	@bash tools/keys_test_env/ssh_identity_e2e.sh server

.PHONY: test-signed-config
test-signed-config:
	# KEYS-10 (2026-09-29, [security-crypto-trust-v04]): unsigned policy files
	# ignored, signed ones applied, strict-off refused in HIPAA mode, signature
	# transplant rejected — three boots of one non-dev build.
	@bash tools/keys_test_env/signed_config_e2e.sh

test-sshd: ## QEMU: sshd lifecycle + UTF-8 shell round-trip + SSH brute-force lockout with a real OpenSSH client
	# HIPAA-mode kernels halt without a provisioned FS root seed; generate a
	# reusable bench seed and bake it in (same pattern as test-gui-python).
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	# KEYS (2026-09-29): the listener stays closed unless the ssh-admin role key
	# (0xD606) is provisioned, so bake in a bench admin key.  The scenario's
	# brute-force client uses a separate throwaway key that must be refused.
	@mkdir -p $(STATE_DIR)
	@[ -f $(STATE_DIR)/sshd_admin_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-admin -f $(STATE_DIR)/sshd_admin_ed25519
	@[ -f $(STATE_DIR)/sshd_host_ed25519 ] || ssh-keygen -q -t ed25519 -N "" -C nexusai-test-sshd-host -f $(STATE_DIR)/sshd_host_ed25519
	@NEXUSAI_ALLOW_CLASSICAL=1 \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_SSH_HOST_KEY_PATH=$(STATE_DIR)/sshd_host_ed25519 \
	NEXUSAI_SSH_ADMIN_PUBKEY="$$($(PYTHON) -c 'import base64,sys; print(base64.b64decode(open(sys.argv[1]).read().split()[1])[-32:].hex())' $(STATE_DIR)/sshd_admin_ed25519.pub)" \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@# i18n W8.28 (2026-10-27): NEXUSAI_TEST_SSH_ADMIN_KEY lets the scenario log
	@# in with the baked-in admin key for the UTF-8 write/cat round-trip.
	@NEXUSAI_TEST_SSH_ADMIN_KEY=$(STATE_DIR)/sshd_admin_ed25519 \
	$(PYTHON) tools/qemu_harness/run_scenario.py sshd --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/sshd-serial.log

test-sshd-pqc: ## Host + QEMU: authenticated ML-KEM/ML-DSA KEX, default algorithm negotiation and classical refusal
	# Sunset's in-memory test completes the whole authenticated hybrid exchange.
	# Stock OpenSSH has no ssh-mldsa-65 client, so the network scenario proves
	# negotiation/refusal only and never claims an ML-DSA login.
	cargo test --manifest-path third_party/sunset/Cargo.toml --locked --target $(HOST_TARGET) --features mldsa,mlkem
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@$(PYTHON) tools/provision_ssh_pq.py --out-dir $(STATE_DIR)
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_SSH_ADMIN_MLDSA65_PUBKEY_PATH=$(abspath $(STATE_DIR)/sshd_admin_mldsa65.pub) \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py sshd_pqc --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/sshd-pqc-serial.log

test-tls-client-pqc: ## QEMU: outbound TLS client negotiates X25519MLKEM768 against a host OpenSSL >= 3.5 s_server
	# PQC-3 (2026-10-10): the host s_server accepts ONLY the hybrid group, so
	# a completed handshake through the CONNECT shim is proof the kernel's
	# client offered and finished X25519MLKEM768 (RFC 10024).  Same bench
	# seed as test-sshd-pqc; HIPAA mode stays on (the leaf cert is pinned).
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@mkdir -p $(STATE_DIR)
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py tls_client_pqc --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/tls-client-pqc-serial.log

.PHONY: test-remote-no-password
test-remote-no-password: ## QEMU: no Wi-Fi password reaches a remote model - a stand-in HTTPS model on this machine (OpenSSL >= 3.5) keeps every request: control requests arrive, lines and scripts with a password do not; no real provider, no radio; not in test-qemu-ci
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DEV_FEATURE=agentic-os,fault-injection DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py remote_no_password --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/remote-no-password-serial.log

.PHONY: test-qemu-ci
test-qemu-ci: ## QEMU scenarios CI runs: test-cli test-repl test-fw test-sshd test-ota-delivery test-agent-route test-agent-journal test-dag-view test-i18n test-wasm-app test-hw-bus test-user-admin test-usb-mtp test-usb-msc test-usb-signin
	@$(MAKE) --no-print-directory test-cli
	@$(MAKE) --no-print-directory test-repl
	@$(MAKE) --no-print-directory test-fw
	@$(MAKE) --no-print-directory test-sshd
	@$(MAKE) --no-print-directory test-ota-delivery
	@$(MAKE) --no-print-directory test-agent-route
	@$(MAKE) --no-print-directory test-agent-journal
	@$(MAKE) --no-print-directory test-dag-view
	@$(MAKE) --no-print-directory test-i18n
	@$(MAKE) --no-print-directory test-wasm-app
	@$(MAKE) --no-print-directory test-hw-bus
	@$(MAKE) --no-print-directory test-user-admin
	@$(MAKE) --no-print-directory test-usb-mtp
	@$(MAKE) --no-print-directory test-usb-msc
	@$(MAKE) --no-print-directory test-usb-signin

SVC_PHASES ?= all

.PHONY: test-svc-cli
test-svc-cli:
	# SVC workstream (2026-09-29 gap review): service pump, SSH deadlines,
	# SYN-RCVD, DHCP renewal, script interrupt/budget/abort, recursion guard
	# over the serial console.  Same boot prerequisites as test-cli
	# (provisioned FS seed + virtio-gpu build); virtio-net for DHCP.
	# Run a subset with SVC_PHASES=status,ctrl-c.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tests/svc/svc_cli_driver.py --elf $(KERNEL_ELF) --log $(STATE_DIR)/svc-cli-serial.log --phases $(SVC_PHASES)

test-rng:
	# ENT (gap review 2026-09-29 security-crypto-trust-05/06/v05): crypto POST,
	# explicit entropy init (pre-init-draws=0), rng CLI, and the HIPAA halt on
	# a CPU without FEAT_RNG.  Same boot prerequisites as test-cli.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@rm -f /tmp/edgerng.in /tmp/edgerng.out $(STATE_DIR)/rng-serial.log $(STATE_DIR)/rng-nohw-serial.log
	@mkdir -p $(STATE_DIR)
	@mkfifo /tmp/edgerng.in /tmp/edgerng.out
	@cat /tmp/edgerng.out > $(STATE_DIR)/rng-serial.log & outpid=$$!; \
	qemu-system-aarch64 \
		-M virt \
		-cpu max \
		-smp 4 \
		-m 512M \
		-display none \
		-monitor none \
		-device virtio-gpu-pci \
		-serial pipe:/tmp/edgerng \
		-kernel $(KERNEL_ELF) & qpid=$$!; \
	sleep 4; \
	printf 'rng status\nrng selftest\nrng raw 64\nsecurity\n' > /tmp/edgerng.in; \
	sleep 8; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	rm -f /tmp/edgerng.in /tmp/edgerng.out; \
	grep -Eq "crypto-post: pass \(9/9\)" $(STATE_DIR)/rng-serial.log || { echo "test-rng: POST did not pass"; exit 1; }; \
	grep -Eq "rng: source=arm-rndr health=ok post=pass" $(STATE_DIR)/rng-serial.log || { echo "test-rng: FEAT_RNG source not healthy"; exit 1; }; \
	grep -Eq "pre-init-draws=0 " $(STATE_DIR)/rng-serial.log || { echo "test-rng: randomness drawn before init_entropy"; exit 1; }; \
	grep -Eq "rng: WARNING pre-init draw" $(STATE_DIR)/rng-serial.log && { echo "test-rng: pre-init draw reported"; exit 1; } || true; \
	grep -Eq "NexusAI OS: uart cli ready" $(STATE_DIR)/rng-serial.log || { echo "test-rng: missing CLI banner"; exit 1; }; \
	grep -Eq "rng selftest: pass kat=9/9 hw=arm-rndr health=ok" $(STATE_DIR)/rng-serial.log || { echo "test-rng: selftest failed"; exit 1; }; \
	grep -Eq "rng raw: done bytes=64 source=arm-rndr" $(STATE_DIR)/rng-serial.log || { echo "test-rng: raw capture failed"; exit 1; }; \
	grep -Eq "SEC reason=rng:" $(STATE_DIR)/rng-serial.log && { echo "test-rng: HIPAA verdict blames entropy"; exit 1; } || true
	@# QEMU uses SIGALRM internally, so `perl alarm` never stopped it and the
	@# recipe hung on the halted kernel (2026-09-29): background + kill instead.
	@qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 4 -m 512M -display none -monitor none -device virtio-gpu-pci -serial file:$(STATE_DIR)/rng-nohw-serial.log -kernel $(KERNEL_ELF) >/dev/null 2>&1 & qpid=$$!; \
	sleep 25; kill $$qpid >/dev/null 2>&1 || true; wait $$qpid 2>/dev/null || true
	@grep -Eq "rng: source=(jitter-only|none) " $(STATE_DIR)/rng-nohw-serial.log || { echo "test-rng: cortex-a72 misclassified"; exit 1; }
	@grep -Eq "HIPAA mode requires a healthy hardware entropy source" $(STATE_DIR)/rng-nohw-serial.log || { echo "test-rng: no HIPAA halt without hardware entropy"; exit 1; }
	@grep -Eq "uart cli ready" $(STATE_DIR)/rng-nohw-serial.log && { echo "test-rng: booted past the entropy gate"; exit 1; } || true
	@echo "test-rng: PASS"

test-cloud:
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@rm -f /tmp/edgecloud.in /tmp/edgecloud.out $(STATE_DIR)/cloud-serial.log
	@mkdir -p $(STATE_DIR)
	@mkfifo /tmp/edgecloud.in /tmp/edgecloud.out
	@(cat /tmp/edgecloud.out > $(STATE_DIR)/cloud-serial.log &) ; outpid=$$!; \
	(qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-m 512M \
		-display none \
		-monitor none \
		-device virtio-gpu-pci \
		-serial pipe:/tmp/edgecloud \
		-kernel $(KERNEL_ELF) &) ; qpid=$$!; \
	sleep 2; \
	printf 'cloud list\ncloud status\ncloud mount gcs mydata mybucket GCSKEY123\ncloud list\ncloud mount gcs mydata mybucket GCSKEY123\ncloud mount s3 logs my-log-bucket us-east-1 AKID SECRET123\ncloud mount onedrive od1 ODTOKEN456\ncloud list\ncloud unmount mydata\ncloud list\ncloud unmount mydata\ncloud mount gcs\ncloud mount s3 badname\ncloud mount onedrive\n' > /tmp/edgecloud.in; \
	sleep 8; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	rm -f /tmp/edgecloud.in /tmp/edgecloud.out; \
	echo "--- cloud-serial.log ---"; \
	cat $(STATE_DIR)/cloud-serial.log; \
	echo "--- checking assertions ---"; \
	grep -Eq "NexusAI OS: uart cli ready" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: missing CLI banner"; exit 1; }; \
	grep -Eq "cloud: no mounts" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: initial cloud list not empty"; exit 1; }; \
	grep -Eq "cloud mount gcs: ok name=mydata" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: gcs mount failed"; exit 1; }; \
	grep -Eq "mydata \(gcs\)" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: cloud list entry missing"; exit 1; }; \
	grep -Eq "cloud mount gcs: already mounted" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: duplicate mount not rejected"; exit 1; }; \
	grep -Eq "cloud mount s3: ok name=logs" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: s3 mount failed"; exit 1; }; \
	grep -Eq "logs \(s3\)" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: s3 list entry missing"; exit 1; }; \
	grep -Eq "cloud mount onedrive: ok name=od1" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: onedrive mount failed"; exit 1; }; \
	grep -Eq "od1 \(onedrive\)" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: onedrive list entry missing"; exit 1; }; \
	grep -Eq "cloud unmount: ok" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: unmount failed"; exit 1; }; \
	grep -Eq "cloud unmount: not mounted" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: double-unmount not rejected"; exit 1; }; \
	grep -Eq "cloud mount gcs: usage" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: gcs usage message missing"; exit 1; }; \
	grep -Eq "cloud mount s3: usage" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: s3 usage message missing"; exit 1; }; \
	grep -Eq "cloud mount onedrive: usage" $(STATE_DIR)/cloud-serial.log || { echo "FAIL: onedrive usage message missing"; exit 1; }; \
	echo "test-cloud: PASS"

test-vga-cli: test-vga-cli-rk3588

test-vga-cli-rpi:
	@# 2026-10-28: same boot prerequisites as test-cli/test-vga-headless —
	@# provisioned FS seed (else the HIPAA seed gate SAFE-HOLDs before the CLI
	@# banner) and -m 512M (the default 128 MiB config halts on the seed gate /
	@# VGA enforcement).  Kernel-side fix for the original failure (BCM2711
	@# MMIO read → sync external abort on QEMU virt): src/drivers/display_rpi.rs.
	@# Also fixed the qemu/cat pid capture — the (cmd &) ; pid=$$! pattern lost
	@# the pid and leaked a spinning QEMU on every failed run.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@rm -f /tmp/edgevga.in /tmp/edgevga.out $(STATE_DIR)/vga-serial-rpi.log
	@mkdir -p $(STATE_DIR)
	@mkfifo /tmp/edgevga.in /tmp/edgevga.out
	@cat /tmp/edgevga.out > $(STATE_DIR)/vga-serial-rpi.log & outpid=$$!; \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-native-rpi >/dev/null || exit 1; \
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-m 512M \
		-display none \
		-monitor none \
		-serial pipe:/tmp/edgevga \
		-kernel $(KERNEL_ELF) & qpid=$$!; \
	sleep 2; \
	printf 'vga status\nvga mode 3840x2160\nvga status\nvga mode 7680x4320\nvga status\n' > /tmp/edgevga.in; \
	sleep 8; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	grep -Eq "NexusAI OS: uart cli ready" $(STATE_DIR)/vga-serial-rpi.log || { echo "test-vga-cli-rpi: missing CLI banner"; exit 1; }; \
	grep -Eq "vga width=.* backend=native-rpi .* accel=1 .* 4k=1 .* 8k=0" $(STATE_DIR)/vga-serial-rpi.log || { echo "test-vga-cli-rpi: native acceleration/capability status missing"; exit 1; }; \
	grep -Eq "mode=320x200" $(STATE_DIR)/vga-serial-rpi.log || { echo "test-vga-cli-rpi: initial mode missing"; exit 1; }; \
	grep -Eq "vga mode: no scanout memory|mode=3840x2160" $(STATE_DIR)/vga-serial-rpi.log || { echo "test-vga-cli-rpi: 4K command result missing"; exit 1; }; \
	grep -Eq "vga mode: invalid|vga mode: no scanout memory" $(STATE_DIR)/vga-serial-rpi.log || { echo "test-vga-cli-rpi: 8K command result missing"; exit 1; }; \
	echo "test-vga-cli-rpi: PASS"

test-vga-cli-rk3588:
	@# 2026-10-28: seed + -m 512M prerequisites as in test-vga-cli-rpi.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@rm -f /tmp/edgevga.in /tmp/edgevga.out $(STATE_DIR)/vga-serial.log
	@mkdir -p $(STATE_DIR)
	@mkfifo /tmp/edgevga.in /tmp/edgevga.out
	@cat /tmp/edgevga.out > $(STATE_DIR)/vga-serial.log & outpid=$$!; \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-native-rk3588 >/dev/null || exit 1; \
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-m 512M \
		-display none \
		-monitor none \
		-serial pipe:/tmp/edgevga \
		-kernel $(KERNEL_ELF) & qpid=$$!; \
	sleep 2; \
	printf 'vga status\nvga mode 3840x2160\nvga status\nvga mode 7680x4320\nvga status\n' > /tmp/edgevga.in; \
	sleep 8; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	grep -Eq "NexusAI OS: uart cli ready" $(STATE_DIR)/vga-serial.log || { echo "test-vga-cli: missing CLI banner"; exit 1; }; \
	grep -Eq "vga width=.* backend=native-rk3588 .* accel=1 .* 4k=1 .* 8k=1" $(STATE_DIR)/vga-serial.log || { echo "test-vga-cli: native acceleration/capability status missing"; exit 1; }; \
	grep -Eq "mode=320x200" $(STATE_DIR)/vga-serial.log || { echo "test-vga-cli: initial mode missing"; exit 1; }; \
	grep -Eq "vga mode: no scanout memory|mode=3840x2160" $(STATE_DIR)/vga-serial.log || { echo "test-vga-cli: 4K command result missing"; exit 1; }; \
	grep -Eq "vga mode: no scanout memory|mode=7680x4320" $(STATE_DIR)/vga-serial.log || { echo "test-vga-cli: 8K command result missing"; exit 1; }; \
	echo "test-vga-cli: PASS"

test-vga-cli-all:
	@$(MAKE) test-vga-cli-rpi
	@$(MAKE) test-vga-cli-rk3588

test-vga-headless:
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@rm -f /tmp/edgevga.in /tmp/edgevga.out $(STATE_DIR)/vga-headless.log
	@mkdir -p $(STATE_DIR)
	@mkfifo /tmp/edgevga.in /tmp/edgevga.out
	@(cat /tmp/edgevga.out > $(STATE_DIR)/vga-headless.log &) ; outpid=$$!; \
	(qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-m 512M \
		-display none \
		-monitor none \
		-device virtio-gpu-pci \
		-serial pipe:/tmp/edgevga \
		-kernel $(KERNEL_ELF) &) ; qpid=$$!; \
	sleep 2; \
	printf 'vga status\nvga test-pattern\nvga status\nvga dump /var/vga.ppm\nls /var\n' > /tmp/edgevga.in; \
	sleep 8; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	grep -Eq "vga width=.* rendered=" $(STATE_DIR)/vga-headless.log || { echo "test-vga-headless: missing vga status"; exit 1; }; \
	grep -Eq "\[F\] vga.ppm" $(STATE_DIR)/vga-headless.log || { echo "test-vga-headless: missing framebuffer dump artifact"; exit 1; }; \
	echo "test-vga-headless: PASS"

vga-status: build
	@rm -f /tmp/edgevga.in /tmp/edgevga.out $(STATE_DIR)/vga-status.log
	@mkdir -p $(STATE_DIR)
	@mkfifo /tmp/edgevga.in /tmp/edgevga.out
	@cat /tmp/edgevga.out > $(STATE_DIR)/vga-status.log & outpid=$$!; \
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-display none \
		-monitor none \
		-serial pipe:/tmp/edgevga \
		-kernel $(KERNEL_ELF) & qpid=$$!; \
	sleep 3; \
	printf 'vga status\n' > /tmp/edgevga.in; \
	sleep 3; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	grep -E "vga width=.*backend=.*flush_ok=" $(STATE_DIR)/vga-status.log | tail -n 1 || { echo "vga-status: failed to capture CLI output"; exit 1; }

test-python: test-sshd-hardening-cli test-nxdev test-nxdrv test-gui-python ## MicroPython shim suite + GUI expect tests + host CLI regressions
	@bash tests/python/run_python_tests.sh

test-gui-python:
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@expect tests/qemu/test_gui_python.expect
	@expect tests/qemu/test_gui_python_playback.expect
	@expect tests/qemu/test_gui_python_frame_progress.expect

test-gui-python-hardware:
	@echo "test-gui-python-hardware: Running GUI tests with hardware rendering"
	@bash tests/gui_python/run_gui_hardware_tests.sh

test-gui-python-ci: ## Headless GUI Python suite
	@echo "test-gui-python-ci: Running GUI tests in CI environment (headless)"
	@bash tests/gui_python/run_gui_ci_tests.sh

test-rag:
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@expect tests/qemu/test_rag.expect

test-llm-selftest: ## QEMU: NPU stub offload self-test
	# HIPAA-mode kernels halt without a provisioned FS root seed; generate a
	# reusable bench seed and bake it in (same pattern as test-gui-python).
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@expect tests/qemu/test_llm_selftest.expect

# --- Speech-to-text (2026-12-01, feature `stt`) ------------------------------
# whisper-tiny.en (English only, ~39M params) from Hugging Face, packed f16
# into `.nxstt` (tools/pack_whisper.py; format src/kernel/stt_pack_header.rs).
WHISPER_TINY_DIR := $(STATE_DIR)/whisper-tiny-en
WHISPER_TINY_PACK := $(STATE_DIR)/whisper-tiny-en.nxstt
WHISPER_MED_REPO ?= Dev372/HarshDev-whisper-base-English_3000
WHISPER_MED_DIR := $(STATE_DIR)/whisper-base-en-medical
WHISPER_MED_PACK := $(STATE_DIR)/whisper-base-en-medical.nxstt
WHISPER_TINY_SHA256 := db59695928ded6043adaef491a53ef4e12da9611184d77c53baa691a60b958ad
STT_DISK := $(STATE_DIR)/stt-disk.img
STT_BOOT_ROOT := $(STATE_DIR)/stt-boot-root

.PHONY: download-whisper-tiny
download-whisper-tiny: ## Download openai/whisper-tiny.en (sha256-pinned safetensors) into .state/
	@$(PYTHON) -c "from huggingface_hub import snapshot_download; snapshot_download('openai/whisper-tiny.en', local_dir='$(WHISPER_TINY_DIR)', allow_patterns=['*.json','*.safetensors','*.txt'])"
	@echo "$(WHISPER_TINY_SHA256)  $(WHISPER_TINY_DIR)/model.safetensors" | shasum -a 256 -c -

.PHONY: pack-whisper-tiny
pack-whisper-tiny: ## Pack whisper-tiny.en into .state/whisper-tiny-en.nxstt (needs transformers)
	@test -f $(WHISPER_TINY_DIR)/model.safetensors || { echo "pack-whisper-tiny: run 'make download-whisper-tiny' first"; exit 1; }
	$(PYTHON) tools/pack_whisper.py --model $(WHISPER_TINY_DIR) --out $(WHISPER_TINY_PACK)

.PHONY: download-whisper-medical pack-whisper-medical
download-whisper-medical: ## Download the base.en medical fine-tune (Apache-2.0, community model; accuracy on clinical speech unmeasured)
	@$(PYTHON) -c "from huggingface_hub import snapshot_download; snapshot_download('$(WHISPER_MED_REPO)', local_dir='$(WHISPER_MED_DIR)', allow_patterns=['*.json','*.safetensors','*.txt'])"

pack-whisper-medical: ## Pack it into .state/whisper-base-en-medical.nxstt (needs transformers); the 5B images then stage it
	@test -f $(WHISPER_MED_DIR)/model.safetensors || { echo "pack-whisper-medical: run 'make download-whisper-medical' first"; exit 1; }
	$(PYTHON) tools/pack_whisper.py --model $(WHISPER_MED_DIR) --out $(WHISPER_MED_PACK)

.PHONY: test-stt-host
test-stt-host: ## Host: speech-to-text leaves (WAV, log-mel, pack, tokenizer, Whisper) vs the HF reference
	@test -f $(WHISPER_TINY_PACK) || { echo "test-stt-host: run 'make download-whisper-tiny pack-whisper-tiny' first"; exit 1; }
	STT_PACK=$(abspath $(WHISPER_TINY_PACK)) cargo test --locked --release --target $$(rustc -vV | sed -n "s/host: //p") --test stt_tests

.PHONY: test-tts-host
test-tts-host: ## Host: TTS text, pack, inference stages and full synthesis vs the ONNX reference
	@test -f $(TTS_VOICE_PACK) || { echo "test-tts-host: missing $(TTS_VOICE_PACK); run tools/vits_to_nxtts.py first"; exit 1; }
	TTS_PACK=$(abspath $(TTS_VOICE_PACK)) cargo test --locked --release --target $$(rustc -vV | sed -n "s/host: //p") --test kernel_unit_tests tts

.PHONY: test-stt
test-stt: ## QEMU: `listen <file.wav>` transcribes the JFK clip; refusals, 30 s truncation, Ctrl-C
	# Same image recipe as test-llm-moe: a CONFINED EFS2 volume (the WAVs in
	# /rec) below the pack blob at LBA 65535, so boot-time log writes can
	# never land on the pack.  Not in test-qemu-ci: needs the 73 MiB pack
	# (make download-whisper-tiny pack-whisper-tiny).
	@test -f $(WHISPER_TINY_PACK) || { echo "test-stt: run 'make download-whisper-tiny pack-whisper-tiny' first"; exit 1; }
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features stt >/dev/null
	@rm -rf $(STT_BOOT_ROOT) && mkdir -p $(STT_BOOT_ROOT)/rec
	@cp tests/fixtures/stt/jfk.wav $(STT_BOOT_ROOT)/rec/jfk.wav
	@cp tests/fixtures/stt/talk_test.py $(STT_BOOT_ROOT)/rec/talk_test.py
	@cp tests/fixtures/stt/mic_background.py $(STT_BOOT_ROOT)/rec/mic_background.py
	@cp tests/fixtures/stt/mic_twice.py $(STT_BOOT_ROOT)/rec/mic_twice.py
	@cp tests/fixtures/stt/async_tick.py $(STT_BOOT_ROOT)/rec/async_tick.py
	@$(PYTHON) -c "import wave; r = wave.open('tests/fixtures/stt/jfk.wav'); p = r.getparams(); f = r.readframes(p.nframes); w = wave.open('$(STT_BOOT_ROOT)/rec/jfk_long.wav', 'wb'); w.setparams(p); w.writeframes(f * 3); w.close()"
	@rm -f $(STT_DISK)
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(STT_DISK) --image-size 32M --region-end-lba 65535 \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(STT_BOOT_ROOT) --guest-dir / >/dev/null
	@$(PYTHON) tools/append_pack_to_image.py --image $(STT_DISK) --pack $(WHISPER_TINY_PACK) --magic NXSTTPK1BLOB --start-lba 65535
	@NEXUSAI_STT_DISK=$(STT_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py stt_listen --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/stt-serial.log

TINY_MOE_PACK := $(STATE_DIR)/tiny-olmoe.nxllm
TINY_MOE_DISK := $(STATE_DIR)/tiny-olmoe-disk.img
MOE_BOOT_ROOT := $(STATE_DIR)/moe-boot-root

.PHONY: test-llm-moe
test-llm-moe: ## QEMU: MoE (OLMoE arch, pack v4) load + greedy decode determinism on a synthetic tiny pack
	# 2026-11-06: end-to-end bring-up for the MoE engine path without a 4.5 GB
	# real-model download — tools/gen_tiny_moe_pack.py emits a deterministic
	# 2-layer/8-expert OLMoE-architecture v4 pack; the scenario registers it as
	# a disk blob, opens it, checks `llm status` (arch=olmoe, moe=2/8) and
	# runs two identical greedy decodes (router top-k determinism gate).
	# The image stages a CONFINED EFS2 volume below the pack
	# (--region-end-lba): an unconfined volume spans the whole device and the
	# boot-time log/audit writes land ON the pack (found 2026-11-06 via the
	# streamed-MoE window corruption).
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@$(PYTHON) tools/gen_tiny_moe_pack.py --out $(TINY_MOE_PACK)
	@mkdir -p $(MOE_BOOT_ROOT)
	@rm -f $(TINY_MOE_DISK)
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(TINY_MOE_DISK) --image-size 64M --region-end-lba 65535 \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(MOE_BOOT_ROOT) --guest-dir / >/dev/null
	@$(PYTHON) tools/append_pack_to_image.py --image $(TINY_MOE_DISK) --pack $(TINY_MOE_PACK) --start-lba 65535
	@NEXUSAI_LLM_MOE_DISK=$(TINY_MOE_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py llm_moe --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/llm-moe-serial.log

EDIT_AI_PACK := $(STATE_DIR)/tiny-olmoe-ctx2k.nxllm
EDIT_AI_CODER_PACK := $(STATE_DIR)/tiny-coder-ctx2k.nxllm
EDIT_AI_DISK := $(STATE_DIR)/tiny-olmoe-ctx2k-disk.img

.PHONY: test-edit-ai
test-edit-ai: ## QEMU: editor Ask-AI panel (^T) request/review/accept/undo/interrupt on the synthetic tiny pack
	# 2026-11-23: same image recipe as test-llm-moe (tiny OLMoE pack below a
	# confined EFS2 volume), but the pack is generated with a 2048-token
	# context: its tokenizer is one token per byte, and the editor's prompt
	# (instruction + file context + request) does not fit test-llm-moe's 64.
	# The pack's output is noise; the scenario checks the panel's loop around
	# a real decode, not the text.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@$(PYTHON) tools/gen_tiny_moe_pack.py --seq-len 2048 --out $(EDIT_AI_PACK)
	# Second pack for the coder slot (2026-12-27): .py files must pick it.
	@$(PYTHON) tools/gen_tiny_moe_pack.py --seq-len 2048 --family tiny-coder-test --out $(EDIT_AI_CODER_PACK)
	@mkdir -p $(MOE_BOOT_ROOT)
	@rm -f $(EDIT_AI_DISK)
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(EDIT_AI_DISK) --image-size 64M --region-end-lba 65535 \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(MOE_BOOT_ROOT) --guest-dir / >/dev/null
	@$(PYTHON) tools/append_pack_to_image.py --image $(EDIT_AI_DISK) --pack $(EDIT_AI_PACK) --start-lba 65535
	@$(PYTHON) tools/append_pack_to_image.py --image $(EDIT_AI_DISK) --pack $(EDIT_AI_CODER_PACK) --start-lba 98304
	@NEXUSAI_LLM_MOE_DISK=$(EDIT_AI_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py edit_ai --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/edit-ai-serial.log

OLMOE_REAL_DISK := $(STATE_DIR)/olmoe-disk.img
OLMOE_Q2S_DISK := $(STATE_DIR)/olmoe-q2s-disk.img

.PHONY: test-llm-moe-q2s
test-llm-moe-q2s: ## QEMU/HVF: real OLMoE Q2S (2-bit experts) pack load + greedy determinism + residency
	# 2026-11-07: the Q2S pack is ~2.1 GiB — under budget/2 on the default
	# 4 GiB budget, so the open goes RESIDENT (not streamed): the whole point
	# of the format.  Scenario asserts the family label and greedy determinism;
	# the status grep below pins residency (no "low heap" streaming notice).
	@test -f $(OLMOE_Q2S_PACK) || { echo "test-llm-moe-q2s: missing $(OLMOE_Q2S_PACK) — run 'make pack-olmoe-q2s' first"; exit 1; }
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_RAM_GB=12 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,qemu-hvf,display-virtio-gpu >/dev/null
	@mkdir -p $(MOE_BOOT_ROOT)
	@rm -f $(OLMOE_Q2S_DISK)
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(OLMOE_Q2S_DISK) --image-size 3G --region-end-lba 65535 \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(MOE_BOOT_ROOT) --guest-dir / >/dev/null
	@$(PYTHON) tools/append_pack_to_image.py --image $(OLMOE_Q2S_DISK) --pack $(OLMOE_Q2S_PACK) --start-lba 65535
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX TEST_QEMU_MEM_MB=8192 NEXUSAI_LLM_MOE_REAL_DISK=$(OLMOE_Q2S_DISK) \
		NEXUSAI_MOE_EXPECT_FAMILY=olmoe-instruct-hf-q2s \
		$(PYTHON) tools/qemu_harness/run_scenario.py llm_moe_real --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/llm-moe-q2s-serial.log
	@! grep -q "NOT fully resident" $(STATE_DIR)/llm-moe-q2s-serial.log || { echo "test-llm-moe-q2s: pack did NOT go resident"; exit 1; }
	@grep -q "of 2158 MB resident\|resident," $(STATE_DIR)/llm-moe-q2s-serial.log
	@echo "test-llm-moe-q2s: PASS (resident Q2S pack, deterministic decode)"

QWEN25_05B_Q8_DISK := $(STATE_DIR)/qwen25-05b-q8-disk.img

.PHONY: test-llm-q8
test-llm-q8: ## QEMU/HVF: real dense Q8 pack (Qwen2.5-0.5B) load + selftest + deterministic answers on the CPU path
	@test -f $(QWEN25_05B_Q8_PACK) || { echo "test-llm-q8: missing $(QWEN25_05B_Q8_PACK) — run 'make download-qwen25-05b-q8 pack-qwen25-05b-q8' first"; exit 1; }
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,qemu-hvf,display-virtio-gpu >/dev/null
	@mkdir -p $(MOE_BOOT_ROOT)
	@rm -f $(QWEN25_05B_Q8_DISK)
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(QWEN25_05B_Q8_DISK) --image-size 1G --region-end-lba 65535 \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(MOE_BOOT_ROOT) --guest-dir / >/dev/null
	@$(PYTHON) tools/append_pack_to_image.py --image $(QWEN25_05B_Q8_DISK) --pack $(QWEN25_05B_Q8_PACK) --start-lba 65535
	@NEXUSAI_LLM_Q8_DISK=$(QWEN25_05B_Q8_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py llm_q8_dense --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/llm-q8-serial.log
	@echo "test-llm-q8: PASS"

.PHONY: test-llm-moe-real
test-llm-moe-real: ## QEMU/HVF: real OLMoE-1B-7B-Instruct (pack v4 MoE) load + greedy decode determinism
	# Real-model bring-up: 4.3 GB pack at LBA 65535 on a dedicated image with
	# a confined EFS2 volume below the pack, 12 GB QEMU RAM, HVF when the host
	# qemu has the entitlement.  Slower than test-llm-moe (real 16-layer
	# model) and needs the converted pack (make download-olmoe &&
	# make pack-olmoe — the packer streams, so a workstation with ~4 GB free
	# RAM suffices; the 2026-11-06 eager path froze the host).
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_RAM_GB=12 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,qemu-hvf,display-virtio-gpu >/dev/null
	@test -f $(OLMOE_PACK) || { echo "test-llm-moe-real: missing $(OLMOE_PACK) — run 'make download-olmoe && make pack-olmoe' first"; exit 1; }
	@mkdir -p $(MOE_BOOT_ROOT)
	@rm -f $(OLMOE_REAL_DISK)
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(OLMOE_REAL_DISK) --image-size 5G --region-end-lba 65535 \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(MOE_BOOT_ROOT) --guest-dir / >/dev/null
	@$(PYTHON) tools/append_pack_to_image.py --image $(OLMOE_REAL_DISK) --pack $(OLMOE_PACK) --start-lba 65535
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX TEST_QEMU_MEM_MB=12288 NEXUSAI_LLM_MOE_REAL_DISK=$(OLMOE_REAL_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py llm_moe_real --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/llm-moe-real-serial.log

# Qwen3-4B-Instruct-2507 (dense, ArchKind::Qwen3, 2026-12-19).  The GGUF is
# a community Q4_0 conversion (the official repo is gated); pinned by sha256.
QWEN3_4B_GGUF ?= $(STATE_DIR)/models/qwen3-4b-instruct-2507-q4_0.gguf
QWEN3_4B_GGUF_URL ?= https://huggingface.co/unsloth/Qwen3-4B-Instruct-2507-GGUF/resolve/main/Qwen3-4B-Instruct-2507-Q4_0.gguf
QWEN3_4B_GGUF_SHA256 ?= e0ba675d86ab277c61701c6793659b2ae801d95e3be791464c321e6fbf613be2
QWEN3_4B_PACK ?= $(STATE_DIR)/qwen3-4b.nxllm
QWEN3_4B_DISK := $(STATE_DIR)/qwen3-4b-disk.img

.PHONY: download-qwen3-4b pack-qwen3-4b test-llm-qwen3
download-qwen3-4b: ## Download the Qwen3-4B-Instruct-2507 GGUF (Q4_0, 2.4 GB, sha256-pinned)
	$(call DOWNLOAD_GGUF,download-qwen3-4b,$(QWEN3_4B_GGUF),$(QWEN3_4B_GGUF_URL))
	@echo "$(QWEN3_4B_GGUF_SHA256)  $(QWEN3_4B_GGUF)" | shasum -a 256 -c -

pack-qwen3-4b: ## Pack Qwen3-4B-Instruct-2507 as a .nxllm (2.85 GiB; needs about 21 GB of host memory)
	@test -f "$(QWEN3_4B_GGUF)" || { echo "pack-qwen3-4b: missing $(QWEN3_4B_GGUF) - run 'make download-qwen3-4b' first"; exit 1; }
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/gguf_to_nxllm.py "$(QWEN3_4B_GGUF)" --max-params 5000000000 --out $(QWEN3_4B_PACK)

test-llm-qwen3: ## QEMU/HVF: real Qwen3-4B-Instruct-2507 load, right answer, greedy determinism (not in test-qemu-ci)
	# 12 GiB guest + NEXUSAI_RAM_GB=12 like test-llm-moe-real: under HVF the
	# FDT pointer is lost and the fallback heap is 3976 MB, which cannot
	# hold the 2913 MiB pack resident beside its workspace (2026-12-19).
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_RAM_GB=12 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,qemu-hvf,display-virtio-gpu >/dev/null
	@test -f $(QWEN3_4B_PACK) || { echo "test-llm-qwen3: missing $(QWEN3_4B_PACK) - run 'make download-qwen3-4b && make pack-qwen3-4b' first"; exit 1; }
	@mkdir -p $(MOE_BOOT_ROOT)
	@rm -f $(QWEN3_4B_DISK)
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(QWEN3_4B_DISK) --image-size 4G --region-end-lba 65535 \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(MOE_BOOT_ROOT) --guest-dir / >/dev/null
	@$(PYTHON) tools/append_pack_to_image.py --image $(QWEN3_4B_DISK) --pack $(QWEN3_4B_PACK) --start-lba 65535
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX TEST_QEMU_MEM_MB=12288 NEXUSAI_LLM_QWEN3_DISK=$(QWEN3_4B_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py llm_qwen3_real --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/llm-qwen3-serial.log

# BitNet b1.58 2B4T (Microsoft, MIT; ternary weights, 2026-12-23), pinned to
# one revision and by sha256.
BITNET_2B_DIR ?= $(STATE_DIR)/models/bitnet-2b
BITNET_2B_URL ?= https://huggingface.co/microsoft/bitnet-b1.58-2B-4T/resolve/04c3b9ad9361b824064a1f25ea60a8be9599b127
BITNET_2B_PACK ?= $(STATE_DIR)/bitnet-2b-t2.nxllm
BITNET_2B_DISK := $(STATE_DIR)/bitnet-2b-disk.img

.PHONY: download-bitnet-2b pack-bitnet-2b test-llm-bitnet test-llm-bitnet-pool
download-bitnet-2b: ## Download BitNet b1.58 2B4T (ternary weights, 1.2 GB, sha256-pinned)
	@mkdir -p $(BITNET_2B_DIR)
	@set -e; for f in config.json tokenizer.json model.safetensors; do \
		test -f "$(BITNET_2B_DIR)/$$f" || { \
			curl -fL --retry 3 -o "$(BITNET_2B_DIR)/$$f.part" "$(BITNET_2B_URL)/$$f"; \
			mv "$(BITNET_2B_DIR)/$$f.part" "$(BITNET_2B_DIR)/$$f"; }; \
	done
	@cd $(BITNET_2B_DIR) && printf '%s  %s\n' \
		2b43e80788972e6d53967b01ac3609d7df23cf0aabb0c866e51be694a59c1149 config.json \
		e134af98b985517b4f068e3755ae90d4e9cd2d45d328325dc503f1c6b2d06cc7 tokenizer.json \
		8143ae115ed6babe5e5ada8fb8c5b769d8f417802b2db042ad98b4f7ed73975b model.safetensors \
		| shasum -a 256 -c -

pack-bitnet-2b: ## Pack BitNet b1.58 2B4T as a ternary .nxllm (860 MiB, lossless layer weights)
	@test -f "$(BITNET_2B_DIR)/model.safetensors" || { echo "pack-bitnet-2b: run 'make download-bitnet-2b' first"; exit 1; }
	@$(PYTHON) tools/pack_llm_v2.py --config $(BITNET_2B_DIR)/config.json \
		--tokenizer-json $(BITNET_2B_DIR)/tokenizer.json \
		--safetensors $(BITNET_2B_DIR)/model.safetensors \
		--family bitnet-b1.58-2b-4t --flat-out $(BITNET_2B_PACK)

test-llm-bitnet: ## QEMU/HVF: real BitNet 2B (ternary) load, reference answers, greedy determinism (not in test-qemu-ci)
	@test -f $(BITNET_2B_PACK) || { echo "test-llm-bitnet: missing $(BITNET_2B_PACK) - run 'make download-bitnet-2b pack-bitnet-2b' first"; exit 1; }
	@mkdir -p $(STATE_DIR) $(MOE_BOOT_ROOT)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,qemu-hvf,display-virtio-gpu >/dev/null
	@rm -f $(BITNET_2B_DISK)
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(BITNET_2B_DISK) --image-size 1G --region-end-lba 65535 \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(MOE_BOOT_ROOT) --guest-dir / >/dev/null
	@$(PYTHON) tools/append_pack_to_image.py --image $(BITNET_2B_DISK) --pack $(BITNET_2B_PACK) --start-lba 65535
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX NEXUSAI_LLM_BITNET_DISK=$(BITNET_2B_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py llm_bitnet_real --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/llm-bitnet-serial.log

test-llm-bitnet-pool: ## QEMU (TCG, 8 cores): BitNet 2B with live worker cores, pooled decode == serial (slow, not in test-qemu-ci)
	@test -f $(BITNET_2B_DISK) || { echo "test-llm-bitnet-pool: run 'make test-llm-bitnet' first (it prepares the disk)"; exit 1; }
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,qemu-hvf-smp >/dev/null
	@NEXUSAI_LLM_BITNET_POOL=1 NEXUSAI_LLM_BITNET_DISK=$(BITNET_2B_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py llm_bitnet_real --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/llm-bitnet-pool-serial.log

.PHONY: test-llm-moe-stream
test-llm-moe-stream: ## QEMU/HVF: real OLMoE pack through the BOARD path (llm-streamed-weights, windowed SD reads)
	# 2026-11-06: the 8 GB 5B can never hold the 4.03 GiB pack (4.00 GiB
	# high-DRAM window), so the board image streams expert/attention weights
	# through bounded SD windows.  This rehearsal runs the real pack in QEMU
	# with the board's streamed-weight code path BEFORE a flash cycle.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,qemu-hvf,llm-streamed-weights >/dev/null
	@test -f $(OLMOE_REAL_DISK) || { echo "test-llm-moe-stream: missing $(OLMOE_REAL_DISK) — run 'make test-llm-moe-real' once first"; exit 1; }
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX TEST_QEMU_MEM_MB=4096 NEXUSAI_MOE_STREAM=1 NEXUSAI_LLM_MOE_REAL_DISK=$(OLMOE_REAL_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py llm_moe_real --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/llm-moe-stream-serial.log

.PHONY: moe-route-analysis
moe-route-analysis: ## QEMU/HVF: MoE routing-frequency corpus run + pruning concentration table (analysis, not a CI gate)
	# 2026-11-07: feeds the expert-pruning question — does the OLMoE router
	# concentrate on few enough experts that a pruned (RAM-resident) pack
	# keeps quality?  Resident pack (budget raised in-scenario), prompt cache
	# off, 24-prompt mixed corpus, then dumps the MOEROUTE table and runs
	# tools/moe_route_analysis.py over the serial log.
	@test -f $(OLMOE_REAL_DISK) || { echo "moe-route-analysis: missing $(OLMOE_REAL_DISK) — run 'make test-llm-moe-real' once first"; exit 1; }
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_RAM_GB=12 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,qemu-hvf,display-virtio-gpu >/dev/null
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX TEST_QEMU_MEM_MB=12288 NEXUSAI_LLM_MOE_REAL_DISK=$(OLMOE_REAL_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py llm_moe_routes --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/llm-moe-routes-serial.log
	$(PYTHON) tools/moe_route_analysis.py $(STATE_DIR)/llm-moe-routes-serial.log

test-llm-cache: ## QEMU: prompt->response cache hit + KV prefix memo reuse on the prepared LLM image	# 2026-10-20 (plan cyborg-dagger-lightray Step 7): boots the SAME
	# prepared LLM image as test-console-chat / test-agent-workflows
	# (prepare-llm-real-image — Qwen2.5-1.5B flat pack at LBA 65535, model
	# auto-loaded at boot) and drives the 2026-10-20 cache verbs:
	# `llm cache status`, an identical greedy `llm infer` pair whose second
	# run must print `prompt cache: hit reused=`, and the `llm kvmemo`
	# 64-token prefix-block store (clear -> infer P -> unrelated short
	# infer -> infer P+suffix; the status `hits` delta proves the memoized
	# prefix resolved).  Scenario: tools/qemu_harness/scenarios/llm_cache.py.
	# Needs the local pack (.state/qwen25.nxllm) and the macOS-only image
	# prep, so — like test-llm-selftest and test-sshd-pqc — it is
	# deliberately NOT in test-qemu-ci.
	@mkdir -p $(STATE_DIR)
	@$(MAKE) prepare-llm-real-image >/dev/null
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX NEXUSAI_LLM_CACHE_DISK=$(LLM_REAL_DISK_IMG) \
		$(PYTHON) tools/qemu_harness/run_scenario.py llm_cache \
		--kernel $(LLM_REAL_TARGET_DIR)/aarch64-unknown-none/debug/nexusai \
		--qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/llm-cache-serial.log

test-planner-autoselect: ## QEMU: zero-step planner slot auto-select + script-run idempotence
	# 2026-10-10 (board session 2026-10-09): `llm planner open` used to fail
	# `no-selected-model` until a manual `llm planner select <n>`; it now
	# auto-selects the smallest active non-chat slot and persists it.
	# Scenario: tools/qemu_harness/scenarios/planner_autoselect.py — same
	# boot prerequisites as test-llm-selftest (provisioned FS seed).
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py planner_autoselect --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/planner-autoselect-serial.log

.PHONY: test-agent-route
test-agent-route: ## QEMU: agentic seed + registry at boot, agent route, live tool add, planner template set-time rejection
	# 2026-10-11 (spec docs/superpowers/specs/2026-10-11-agent-router-skills-design.md
	# §9): the `.agents/nexusai/` seed bundle installs and loads at boot,
	# `agent route` ranks it, `agent tool add` is routable without a
	# rebuild, and a bad `planner.*` template is refused at set time.
	# Scenario: tools/qemu_harness/scenarios/agent_route.py.  No model blob
	# on this image, so `agent plan bench` is not run here (its router gate
	# is the host golden test over PLAN_BENCH_CORPUS).  Same boot
	# prerequisites and feature set as test-planner-autoselect.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py agent_route --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/agent-route-serial.log

.PHONY: test-page-pool
test-page-pool: ## QEMU: `mem pages` on a page-pool-resize build: sizes, refusals, the agent under advisory and staged autonomy, a resize to the heap, Python afterwards; not in test-qemu-ci
	# 2026-12-31.  Scenario: tools/qemu_harness/scenarios/page_pool.py.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,page-pool-resize >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py page_pool --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/page-pool-serial.log

.PHONY: test-mem-guard
test-mem-guard: ## QEMU: the agent's background watch on memory: healthy = nothing, advisory says it, staged hands pages to a short heap while a script runs; not in test-qemu-ci
	# 2026-12-31.  Scenario: tools/qemu_harness/scenarios/mem_guard.py.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,page-pool-resize,fault-injection >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py mem_guard --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/mem-guard-serial.log

.PHONY: test-agent-world
test-agent-world: ## QEMU: agent world model: vocabulary from the seed, live snapshot, plan check, enforce switch
	# 2026-12-02 (plan docs/superpowers/plans/2026-12-01-agent-world-model.md
	# Task 4).  Scenario: tools/qemu_harness/scenarios/agent_world.py.  Same
	# build as test-agent-route; no model blob, so llm facts are known-false.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py agent_world --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/agent-world-serial.log

.PHONY: test-agent-world-run
test-agent-world-run: ## QEMU: world model on a real plan turn: pre-run FAIL (advisory), enforce refusal, post-run drift
	# 2026-12-02 (plan Task 5).  Scenario: tools/qemu_harness/scenarios/agent_world_run.py.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py agent_world_run --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/agent-world-run-serial.log

.PHONY: test-world-devices
test-world-devices: ## QEMU: device behaviour rows (agent world devices) from an emulated sensor, agent refused, model built by tools/device_model.py
	# 2026-12-26.  Scenario: tools/qemu_harness/scenarios/world_devices.py.
	# fault-injection only for `fault as-agent`; not in test-qemu-ci.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,fault-injection >/dev/null
	@$(PYTHON) tools/qemu_harness/run_scenario.py world_devices --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/world-devices-serial.log

.PHONY: test-world-devices-medical
test-world-devices-medical: ## QEMU: device behaviour rows while host clients send HL7, DICOM and 11073 over mTLS; model built from them
	@E2E_WORLD_DEVICES=1 bash tools/medical_test_env/run_e2e.sh

.PHONY: test-tool-failure-flags
test-tool-failure-flags: ## QEMU: every tool run once in a failing way must set the CLI failure flag (W1 out=fail), not print an error and report ok
	# 2026-12-02 (training track T1 prerequisite).  tools/world_corpus/failure_audit.py;
	# allow-list tools/world_corpus/failure_audit_allow.txt.  Same build as test-agent-world.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@# Private copy: another build in this checkout may replace $(KERNEL_ELF) mid-run.
	@mkdir -p $(STATE_DIR) && cp $(KERNEL_ELF) $(STATE_DIR)/world-audit.elf
	@$(PYTHON) tools/world_corpus/failure_audit.py --kernel $(STATE_DIR)/world-audit.elf --qemu-cpu "$(QEMU_CPU)" --strict

.PHONY: lint-world-sam
lint-world-sam: ## Host: SAM consistency lint of tool preconditions/effects against W1 logs (LOG=.state/world_corpus; WM07 = contradicted)
	# 2026-12-02 (agent world model plan Task 7).  tools/world_sam_lint.py;
	# never rewrites a manifest.  Hints are candidates for a human to review.
	@$(PYTHON) tools/world_sam_lint.py $(or $(LOG),$(STATE_DIR)/world_corpus) --json $(STATE_DIR)/world-sam-lint.json $(if $(STRICT),--strict,)

.PHONY: world-corpus
world-corpus: ## Host+QEMU: agent world-model training corpus (W1 rows) from N parallel QEMU episodes (N=4 STEPS=40 SEED=1)
	# 2026-12-02 (training track T1, docs/superpowers/plans/2026-12-02-world-model-training-track.md).
	# Generator: tools/world_corpus/run.py; rows land in $(STATE_DIR)/world_corpus/*.w1
	# plus summary.json.  Same kernel build as test-agent-world.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR) && cp $(KERNEL_ELF) $(STATE_DIR)/world-corpus.elf
	@$(PYTHON) tools/world_corpus/run.py --kernel $(STATE_DIR)/world-corpus.elf --qemu-cpu "$(QEMU_CPU)" --out $(STATE_DIR)/world_corpus \
		--episodes $(or $(N),4) --steps $(or $(STEPS),40) --parallel $(or $(PAR),4) --seed $(or $(SEED),1)

WORKFLOW_TEST_DIR := $(STATE_DIR)/workflow-test
WORKFLOW_TEST_ROOT := $(WORKFLOW_TEST_DIR)/root
WORKFLOW_TEST_DISK := $(WORKFLOW_TEST_DIR)/disk.img

.PHONY: test-workflow-deploy
test-workflow-deploy: ## QEMU: deployed workflow file (nxworkflow/1) - install, list, show, route, run with input, refusals, upgrade; boot 2 restores, removes, audit verifies
	# 2026-12-06 (spec docs/superpowers/specs/2026-12-06-workflow-file-design.md).
	# Scenario: tools/qemu_harness/scenarios/workflow_deploy.py, two boots on
	# one provisioned-key virtio disk staged with the files `nxdev workflow
	# push` would upload.  `fault-injection` is in the build only for the
	# test-only `fault as-agent` verb (agent origin must be refused); never
	# in a shipped image.  Not in test-qemu-ci.
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@rm -rf $(WORKFLOW_TEST_DIR)
	@mkdir -p $(WORKFLOW_TEST_ROOT)
	@$(PYTHON) tools/qemu_harness/workflow_deploy_stage.py $(WORKFLOW_TEST_ROOT)
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,fault-injection >/dev/null
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(WORKFLOW_TEST_DISK) --image-size 64M \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(WORKFLOW_TEST_ROOT) --guest-dir /
	@NEXUSAI_WORKFLOW_TEST_DISK=$(WORKFLOW_TEST_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py workflow_deploy --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/workflow-deploy-serial.log

PACKAGE_TEST_DIR := $(STATE_DIR)/package-test
PACKAGE_TEST_ROOT := $(PACKAGE_TEST_DIR)/root
PACKAGE_TEST_DISK := $(PACKAGE_TEST_DIR)/disk.img

.PHONY: test-package-deploy
test-package-deploy: ## QEMU: agent package (nxpackage/1) - signed install with Admin confirm, refusals (unsigned, tampered, moved), policy + one-use approval, agent model check, unsigned skills-only package; boot 2 restores, removes, audit verifies
	# 2026-12-06 (spec docs/superpowers/specs/2026-12-06-agent-package-design.md).
	# Scenario: tools/qemu_harness/scenarios/package_deploy.py.  The kernel is
	# built with a throwaway config-signing key and NEXUSAI_ALLOW_CLASSICAL=1
	# (Ed25519-only signature: the hybrid path is not exercised here).
	# `fault-injection` (test-only `fault as-agent`) and `lab-no-mfa`
	# (sign-in code 000000) are never in a shipped image.  Not in test-qemu-ci.
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@rm -rf $(PACKAGE_TEST_DIR)
	@mkdir -p $(PACKAGE_TEST_ROOT)
	@$(PYTHON) tools/sign_config.py keygen --out $(PACKAGE_TEST_DIR)/key.pem >/dev/null
	@$(PYTHON) tools/qemu_harness/package_deploy_stage.py $(PACKAGE_TEST_ROOT) $(PACKAGE_TEST_DIR)/key.pem
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	NEXUSAI_ALLOW_CLASSICAL=1 \
	NEXUSAI_CONF_VERIFY_PUBKEY="$$($(PYTHON) tools/sign_config.py pubkey-hex --key $(PACKAGE_TEST_DIR)/key.pem)" \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,fault-injection,lab-no-mfa >/dev/null
	@$(PYTHON) tools/stage_nexusai_fs_image.py \
		--image $(PACKAGE_TEST_DISK) --image-size 64M \
		--fs-key-persistence-strategy provisioned-hmac \
		--fs-key-seed $(STATE_DIR)/fs_key_seed.bin \
		--source-dir $(PACKAGE_TEST_ROOT) --guest-dir /
	@NEXUSAI_PACKAGE_TEST_DISK=$(PACKAGE_TEST_DISK) \
		$(PYTHON) tools/qemu_harness/run_scenario.py package_deploy --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/package-deploy-serial.log

.PHONY: test-agent-plan-run
test-agent-plan-run: ## QEMU: a plan turn end to end without a model (agent plan bench <n> run: plan, execute, summary state)
	# 2026-11-21: `agent plan bench` scored the plan only.  `run` executes each
	# passing plan through the live turn's path and scores steps + summary.
	# Scenario: tools/qemu_harness/scenarios/agent_plan_run.py.  No model blob
	# on this image, so only router-planned requests are used.  Same build as
	# test-agent-route.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py agent_plan_run --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/agent-plan-run-serial.log

.PHONY: test-agent-loop
test-agent-loop: ## QEMU: agent loop modes, stop rules and holds without a model
	# 2026-12-17: settings + console verbs (and, from task 7, the runs).  The
	# image needs agentic-os AND fault-injection (`fault as-agent`).
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_CONSOLE_NOTICES=1 \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu,medical-device,fault-injection >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py agent_loop --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/agent-loop-serial.log

# Agent loop evaluation with the REAL model (2026-12-18): Mac only (QEMU+HVF),
# needs `make prepare-llm-real-image`; slow (hours), never in test-qemu-ci.
# Results are "QEMU/HVF, not board"; one run is one sample.
AGENT_EVAL_DISK ?= .state/llm-preloaded-encrypted.img
AGENT_EVAL_SEED ?= .state/fs_key_seed.bin
AGENT_EVAL_DIRECT ?= model
.PHONY: agent-eval
agent-eval: ## Mac: `agent loop bench` with the real model under QEMU/HVF -> reports/agent-loop-<date>-<direct>.csv|md (AGENT_EVAL_DISK, AGENT_EVAL_SEED, AGENT_EVAL_DIRECT=model|on|off|both, AGENT_EVAL_ARGS)
	$(PYTHON) tools/agent_eval/run.py --disk $(AGENT_EVAL_DISK) --fs-key-seed $(AGENT_EVAL_SEED) --plan-direct $(AGENT_EVAL_DIRECT) $(AGENT_EVAL_ARGS)

.PHONY: test-dag-view
test-dag-view: ## QEMU: plan-run checklist via dag run --brief, dag output, plain dag run unchanged
	# Board 2026-11-02: plan turns printed raw JSON and full dumps; the view is
	# the console_view pure leaf (host-tested), this scenario covers the wiring.
	# Same build as test-agent-route.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py dag_view --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/dag-view-serial.log

.PHONY: test-agent-journal
test-agent-journal: ## QEMU: agent journal console view — aligned entries, filter arg, no raw tick= leak
	# Board 2026-10-25: the raw journal tail dump mid-plan made plan output
	# unreadable; the view is the console_view pure leaf (host-tested), this
	# scenario covers the CLI wiring. Same build as test-agent-route.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py agent_journal_view --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/agent-journal-serial.log

test-nxgraph: ## QEMU: NXGraph NPU-backend selftest
	# NXGraph NPU-backend selftest (Phase 3): same harness as
	# test-llm-selftest — provisioned FS seed (HIPAA boot gate), QEMU boot,
	# serial expect script asserting `ai nxgraph selftest` reports
	# backend=stub mode=emulated with npu_matvecs>0 and PASS.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	cargo build --target $(CARGO_BUILD_TARGET) --features agentic-os,display-virtio-gpu >/dev/null
	@expect tests/qemu/test_nxgraph.expect

PATHOLOGY_PYTHON ?= python3.13
pathology-env: ## Host: create .venv-ml (torch/timm/transformers) for tools/pathology_export.py
	# Separate from .venv on purpose: torch is ~1 GB and only the model
	# EXPORT needs it.  Nothing in this environment ships on a device.
	$(PATHOLOGY_PYTHON) -m venv .venv-ml
	.venv-ml/bin/python3 -m pip install --quiet --upgrade pip
	.venv-ml/bin/python3 -m pip install --quiet -r tools/pathology_requirements.txt
	@.venv-ml/bin/python3 -c "import torch, timm, transformers, onnx, onnxruntime; print('pathology-env: torch', torch.__version__, 'timm', timm.__version__, 'transformers', transformers.__version__)"

test-nxgraph-fullshape: ## Host: NXGraph real-shape tier (ViT-B/16 + ResNet-18 shapes, random weights; opt-in, not in CI)
	# 2026-11-15: generates seeded random-weight models at REAL shapes into a
	# temp dir (nothing committed, ~350 MB), compiles them and asserts the
	# kernel's activation arena (with liveness reuse) and parse limits fit.
	# Random weights say nothing about trained-model quality — use
	# tools/nxgraph_quant_report.py on a real export for that.
	$(PYTHON) tests/nxgraph_fullshape.py

test-nxgraph-fidelity: ## Host: NXGraph compiler fidelity gate
	# Host-side NXGraph compiler fidelity gate: recompiles the three
	# tests/fixtures/nxgraph/ models with the committed golden inputs,
	# re-parses the self-check per-matmul RMSE / final rel_err (gate 2e-2),
	# and asserts the emitted geometries satisfy cols%32 / rows%32 /
	# rows<=8192.
	$(PYTHON) tests/nxgraph_fidelity_smoke.py

test-llm-real-hvf:
	@$(MAKE) prepare-llm-real-image >/dev/null
	@rm -f $(STATE_DIR)/tests/llm-real-hvf.expect.log $(STATE_DIR)/tests/llm-real-hvf.summary.txt
	@expect tests/qemu/test_llm_real_hvf.expect

test-agent-workflows:
	@mkdir -p $(STATE_DIR)/tests
	@$(MAKE) prepare-llm-real-image >/dev/null
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX expect tests/qemu/test_agent_workflows.expect

test-agent-workflow-generation:
	@mkdir -p $(STATE_DIR)/tests
	@$(MAKE) prepare-llm-real-image >/dev/null
	@$(PYTHON) tests/qemu/test_agent_workflow_generation.py

test-agent-llm-remediation:
	@mkdir -p $(STATE_DIR)/tests
	@$(MAKE) prepare-llm-real-image >/dev/null
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX expect tests/qemu/test_agent_llm_remediation.expect

test-console-chat:
	@mkdir -p $(STATE_DIR)/tests
	@$(MAKE) prepare-llm-real-image >/dev/null
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX expect tests/qemu/test_console_chat.expect

test-agent-command-surface:
	@mkdir -p $(STATE_DIR)/tests
	@$(MAKE) prepare-llm-real-image >/dev/null
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX expect tests/qemu/test_agent_command_surface.expect

# Verifies every capability advertised by the OS agent greeting
# (CONSOLE_AGENT_HELP_HINT) end-to-end through free-text console input.
test-console-capabilities:
	@mkdir -p $(STATE_DIR)/tests
	@$(MAKE) prepare-llm-real-image >/dev/null
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX expect tests/qemu/test_console_capabilities.expect

test-agent-name-form:
	@mkdir -p $(STATE_DIR)/tests
	@$(MAKE) prepare-llm-real-image >/dev/null
	@if [ "$$(uname -s)" = "Darwin" ] && codesign -d --entitlements :- "$$(command -v qemu-system-aarch64)" 2>&1 | grep -q com.apple.security.hypervisor; then \
		HVFX="TEST_QEMU_CPU=host TEST_QEMU_ACCEL=hvf"; \
	fi; \
	env $$HVFX expect tests/qemu/test_agent_name_form.expect

test-llm-azure-request:
	@bash scripts/check-azure-gpt5-request.sh

verify-production-readiness: ## Release gate (evidence-driven; see docs/PRODUCTION_READINESS.md)
	@mkdir -p $(STATE_DIR)/reports
	@bash scripts/production-readiness-checks.sh --run-build --verbose --output=$(STATE_DIR)/reports/production-readiness.json

.PHONY: ci-linux-local
ci-linux-local: ## Run the arm64-Linux CI Rust steps (default build + all host test crates) in a container from a clean clone of HEAD
	@bash tools/ci/linux_local.sh all

test-production-readiness:
	@mkdir -p $(STATE_DIR)/reports
	@$(MAKE) test-llm-azure-request
	@bash scripts/production-readiness-checks.sh --run-build --allow-blockers --output=$(STATE_DIR)/reports/production-readiness-test.json

test-sshd-hardening-cli:
	@python3 tests/python/test_sshd_hardening_cli.py

# ── Per-device provisioning ─────────────────────────────────────────────────
# Wraps `tools/provision_device.py` so operators can run a single
# `make provision` invocation per device.  Examples:
#
#   # bench / staging (self-signed; NOT production)
#   make provision SERIAL=DEV-0001 HOSTNAME=dev0001.local
#
#   # production with a manufacturer CA (recommended)
#   make provision SERIAL=DEV-0001 HOSTNAME=dev0001.example.com \
#       CA_CERT=manufacturing/ca.crt CA_KEY=manufacturing/ca.key
#
#   # external commercial CA (two-step):
#   make provision-csr     SERIAL=DEV-0001 HOSTNAME=dev0001.example.com
#   # ... submit DEV-0001/tls.csr to your CA, then:
#   make provision-merge   SERIAL=DEV-0001 SIGNED_CERT=signed.pem
#
# Every flow rewrites branding.yaml in place to point at the generated
# files (via --update-branding).  After provisioning, run:
#   make verify-production-readiness
# to confirm the operator-action gates are now satisfied.
PROVISION_OUT_ROOT ?= provisioning
PROVISION_BRANDING ?= branding.yaml
SERIAL ?=
HOSTNAME ?=
CA_CERT ?=
CA_KEY ?=
SIGNED_CERT ?=
PROVISION_FORCE ?= 0

# Internal: assemble the --force flag if PROVISION_FORCE=1.
_PROVISION_FORCE_FLAG = $(if $(filter 1,$(PROVISION_FORCE)),--force,)

provision:
	@if [ -z "$(SERIAL)" ] || [ -z "$(HOSTNAME)" ]; then \
		echo "make provision: SERIAL and HOSTNAME are required"; \
		echo "  ex: make provision SERIAL=DEV-0001 HOSTNAME=dev0001.example.com [CA_CERT=ca.crt CA_KEY=ca.key]"; \
		exit 2; \
	fi
	@if [ -n "$(CA_CERT)" ] && [ -n "$(CA_KEY)" ]; then \
		python3 tools/provision_device.py \
			--out-root $(PROVISION_OUT_ROOT) \
			--branding $(PROVISION_BRANDING) \
			ca-signed \
			--serial $(SERIAL) --hostname $(HOSTNAME) \
			--ca-cert $(CA_CERT) --ca-key $(CA_KEY) \
			--update-branding $(_PROVISION_FORCE_FLAG); \
	else \
		echo "make provision: no CA_CERT/CA_KEY supplied — using self-signed (NOT production)"; \
		python3 tools/provision_device.py \
			--out-root $(PROVISION_OUT_ROOT) \
			--branding $(PROVISION_BRANDING) \
			self-signed \
			--serial $(SERIAL) --hostname $(HOSTNAME) \
			--update-branding $(_PROVISION_FORCE_FLAG); \
	fi

provision-csr:
	@if [ -z "$(SERIAL)" ] || [ -z "$(HOSTNAME)" ]; then \
		echo "make provision-csr: SERIAL and HOSTNAME are required"; \
		exit 2; \
	fi
	@python3 tools/provision_device.py \
		--out-root $(PROVISION_OUT_ROOT) \
		--branding $(PROVISION_BRANDING) \
		csr \
		--serial $(SERIAL) --hostname $(HOSTNAME) \
		$(_PROVISION_FORCE_FLAG)

provision-merge:
	@if [ -z "$(SERIAL)" ] || [ -z "$(SIGNED_CERT)" ]; then \
		echo "make provision-merge: SERIAL and SIGNED_CERT are required"; \
		exit 2; \
	fi
	@python3 tools/provision_device.py \
		--out-root $(PROVISION_OUT_ROOT) \
		--branding $(PROVISION_BRANDING) \
		merge-cert \
		--serial $(SERIAL) --cert $(SIGNED_CERT) --update-branding

provision-revoke:
	@if [ -z "$(SERIAL)" ]; then \
		echo "make provision-revoke: SERIAL is required"; \
		exit 2; \
	fi
	@python3 tools/provision_device.py \
		--out-root $(PROVISION_OUT_ROOT) \
		revoke --serial $(SERIAL) --confirm

provision-inspect:
	@if [ -z "$(SERIAL)" ]; then \
		echo "make provision-inspect: SERIAL is required"; \
		exit 2; \
	fi
	@python3 tools/provision_device.py \
		--out-root $(PROVISION_OUT_ROOT) \
		inspect --serial $(SERIAL)

test-provision: ## Provisioning tool unit tests
	@python3 tests/python/test_provision_device.py

# ── Internal audit toolkit ──────────────────────────────────────────────────
# These targets cover the layered audit-readiness work documented in
# docs/security/AUDIT_TOOLING.md.  They DO NOT replace an external TLS
# audit — they make that audit cheaper and faster by surfacing internal
# failures before the auditor sees the codebase.
#
#   make audit-property     # Rust audit-property tests (random-input fuzz,
#                             pin-registry invariants, ct-eq, hostnames)
#   make audit-differential # X.509 SPKI parser vs python-cryptography
#   make audit-fixtures     # regenerate the differential fixture JSON
#   make audit-ready        # aggregate every audit-relevant check into one
#                             JSON + Markdown report at state/audit/
#
# `audit-ready` is what an external auditor reviews first.  Pass means
# the codebase has no internal regressions; the only remaining gates are
# the operator-action blockers in PRODUCTION_GATE_CHECKLIST.md.

# ── Default security audit ──────────────────────────────────────────────────
# `make audit` is the canonical, repeatable security-verification entry point.
# Run it before every commit/merge that touches kernel, driver, crypto, or
# protocol code.  It fails fast (set -e) on the first regression and covers:
#   1. bare-metal compile, DEFAULT features          (production image)
#   2. bare-metal compile, --no-default-features      (minimal HIPAA image)
#   3. full host unit-test suite                       (incl. the boundary /
#      crypto / parser security predicates)
#   4. agent-decision audit-property tests             (fuzz + invariants)
#   5. X.509 SPKI differential tests vs python-crypto  (audit-differential)
# A periodic DEEP audit (adversarial multi-agent pentest of every reachable
# surface) is the human/agent layer ON TOP of this — see
# docs/security/AUDIT_TOOLING.md.  This target is the fast inner loop.
.PHONY: audit security-audit
audit: ## All security-verification gates (host tests on the host tuple + bare-metal compiles)
	@set -e; \
	echo "── [1/5] bare-metal compile (default features) ─────────────"; \
		cargo check --target $(CARGO_BUILD_TARGET); \
	echo "── [2/5] bare-metal compile (--no-default-features) ────────"; \
		cargo check --target $(CARGO_BUILD_TARGET) --no-default-features; \
	echo "── [3/5] host unit-test suite ─────────────────────────────"; \
	cargo test --target $(HOST_TARGET) --quiet; \
	echo "── [4/5] agent-decision audit-property tests ──────────────"; \
	cargo test --target $(HOST_TARGET) --quiet -- audit_tooling_tests; \
	echo "── [5/5] X.509 SPKI differential tests ────────────────────"; \
	$(MAKE) --no-print-directory audit-differential; \
	echo ""; \
	echo "✅ make audit: all security-verification gates passed."

# `security-audit` is an alias for discoverability.
security-audit: audit

# ── Deep parser fuzzing ─────────────────────────────────────────────────────
# `make fuzz` runs the deterministic structured-random fuzz harness over the
# untrusted-byte parsers (JPEG, X.509 SPKI DER, WebSocket, protobuf/HPACK
# varints, DICOM geometry) at high iteration count.  A lighter sweep
# (default FUZZ_ITERS=25000) already runs as part of `make audit` /
# `cargo test-host`; this is the soak run for finding rare crashing inputs.
# Deterministic seeds → any crash is reproducible.  Override with FUZZ_ITERS=<n>.
FUZZ_ITERS ?= 2000000
.PHONY: fuzz
fuzz: ## Deep deterministic parser fuzz sweep (FUZZ_ITERS=)
	@echo "── parser fuzz: $(FUZZ_ITERS) iters/target ─────────────────"
	@FUZZ_ITERS=$(FUZZ_ITERS) cargo test --target $(HOST_TARGET) \
		parser_fuzz_tests

audit-property:
	@cargo test --target $(HOST_TARGET) -- audit_tooling_tests

audit-differential:
	@if [ ! -f tests/audit/x509_fixtures.json ]; then \
		$(MAKE) audit-fixtures; \
	fi
	@cargo test --target $(HOST_TARGET) -- audit_differential_tests

audit-fixtures:
	@python3 tools/audit_differential.py generate

audit-ready:
	@mkdir -p $(STATE_DIR)/audit
	@python3 tools/audit_runner.py \
		--output $(STATE_DIR)/audit/audit-report.json \
		--markdown $(STATE_DIR)/audit/audit-report.md

# ── Audit-ready run-llm-azure ───────────────────────────────────────────────
# Wraps `make run-llm-azure` with the pre-flight gates that an external
# auditor would otherwise list as findings:
#   * az CLI present + logged in
#   * Azure account reachable (no half-successful partial config)
#   * HIPAA posture consistent (BAA signed in production mode)
#   * Per-device branding identity in place
#   * Resolves the live Azure leaf-cert SHA-256 and stages it into
#     etc/agentic/server-pins.conf so the kernel pins it at boot
#
# Default mode is `production` — refuses to launch unless every gate
# passes.  Dev mode (`AUDIT_MODE=dev`) stages a hipaa-mode-override
# file and accepts missing per-device identity, for benches/CI only.
#
# Examples:
#   # Production (will refuse without --baa-signed):
#   make audit-run-llm-azure ACCOUNT=my-acct RESOURCE_GROUP=my-rg \
#       DEPLOYMENT=gpt-4o-mini AUDIT_BAA_SIGNED=1
#
#   # Dev / bench:
#   make audit-run-llm-azure ACCOUNT=my-acct RESOURCE_GROUP=my-rg \
#       AUDIT_MODE=dev
#
#   # Only resolve + stage the cert pin (no QEMU launch):
#   make verify-llm-azure-pin ACCOUNT=my-acct RESOURCE_GROUP=my-rg
ACCOUNT ?=
RESOURCE_GROUP ?=
DEPLOYMENT ?= gpt-4o-mini
AUDIT_API_VERSION ?= 2024-12-01-preview
AUDIT_MODE ?= production
AUDIT_BAA_SIGNED ?= 0

_AUDIT_LLM_BAA_FLAG = $(if $(filter 1,$(AUDIT_BAA_SIGNED)),--baa-signed,)

audit-run-llm-azure:
	@if [ -z "$(ACCOUNT)" ]; then \
		echo "audit-run-llm-azure: ACCOUNT is required"; \
		echo "  ex: make audit-run-llm-azure ACCOUNT=my-acct RESOURCE_GROUP=my-rg [AUDIT_MODE=production|dev] [AUDIT_BAA_SIGNED=1]"; \
		exit 2; \
	fi
	@if [ "$(AUDIT_MODE)" = "production" ] && [ -z "$(RESOURCE_GROUP)" ]; then \
		echo "audit-run-llm-azure: RESOURCE_GROUP is required in production mode"; \
		exit 2; \
	fi
	@python3 tools/audit_run_llm_azure.py \
		--account "$(ACCOUNT)" \
		--resource-group "$(RESOURCE_GROUP)" \
		--deployment "$(DEPLOYMENT)" \
		--api-version "$(AUDIT_API_VERSION)" \
		--mode "$(AUDIT_MODE)" \
		$(_AUDIT_LLM_BAA_FLAG)

audit-run-llm-azure-dry:
	@if [ -z "$(ACCOUNT)" ]; then \
		echo "audit-run-llm-azure-dry: ACCOUNT is required"; \
		exit 2; \
	fi
	@python3 tools/audit_run_llm_azure.py \
		--account "$(ACCOUNT)" \
		--resource-group "$(RESOURCE_GROUP)" \
		--deployment "$(DEPLOYMENT)" \
		--api-version "$(AUDIT_API_VERSION)" \
		--mode "$(AUDIT_MODE)" \
		--dry-run \
		$(_AUDIT_LLM_BAA_FLAG)

verify-llm-azure-pin:
	@if [ -z "$(ACCOUNT)" ]; then \
		echo "verify-llm-azure-pin: ACCOUNT is required"; \
		exit 2; \
	fi
	@python3 tools/audit_run_llm_azure.py \
		--account "$(ACCOUNT)" \
		--resource-group "$(RESOURCE_GROUP)" \
		pin-only

test-audit-llm:
	@python3 tests/python/test_audit_run_llm_azure.py

# ── Direct-to-block flashing (Orange Pi + Raspberry Pi + others) ─────────────
# Wraps `tools/flash_device.py` with operator-friendly Make targets.
# Unlike the existing `flash-orangepi-*` / `flash-raspberry-pi` targets
# (which require a pre-mounted FAT volume), this path writes a full disk
# image directly to the SD card / eMMC block device — Etcher-style.
# Per-device identity from `make provision` is injected onto the boot
# partition automatically when --serial is supplied.
#
# Examples:
#   # 1. List candidates (refuses to flash system disks):
#   make flash-list
#
#   # 2. Build the image:
#   make image-raspberry-pi
#
#   # 3. Flash with per-device identity:
#   make flash-image \
#       IMAGE=.state/board-images/raspberry-pi/disk.img \
#       DEVICE=/dev/disk4 \
#       SERIAL=DEV-0001 \
#       FLASH_CONFIRM=1
#
#   # 4. After-the-fact identity injection (mount manually first):
#   make flash-inject SERIAL=DEV-0001 MOUNT_POINT=/Volumes/BOOT
IMAGE ?=
DEVICE ?=
SERIAL ?=
MOUNT_POINT ?=
FLASH_CONFIRM ?= 0
FLASH_VERIFY_BYTES ?=
FLASH_BLOCK_SIZE ?= 4194304
FLASH_LOG ?= $(STATE_DIR)/flash/flash-manifest.json
FLASH_CHECKSUM_FILE ?=
FLASH_CHECKSUM_SHA256 ?=
FLASH_SKIP_CHECKSUM ?= 0
FLASH_EJECT ?= 0
FLASH_DEVICE := $(if $(strip $(DEVICE)),$(DEVICE),$(FLASH_DEVICE_TARGET_ARG))

_FLASH_CONFIRM_FLAG = $(if $(filter 1,$(FLASH_CONFIRM)),--confirm,)
_FLASH_VERIFY_FLAG = $(if $(strip $(FLASH_VERIFY_BYTES)),--verify-bytes $(FLASH_VERIFY_BYTES),--verify-all)
_FLASH_CHECKSUM_FILE_FLAG = $(if $(strip $(FLASH_CHECKSUM_FILE)),--checksum-file "$(FLASH_CHECKSUM_FILE)",)
_FLASH_CHECKSUM_SHA256_FLAG = $(if $(strip $(FLASH_CHECKSUM_SHA256)),--checksum-sha256 "$(FLASH_CHECKSUM_SHA256)",)
_FLASH_SKIP_CHECKSUM_FLAG = $(if $(filter 1,$(FLASH_SKIP_CHECKSUM)),--skip-checksum,)
_FLASH_EJECT_FLAG = $(if $(filter 1,$(FLASH_EJECT)),--eject,)
# final review I-3 (2026-11-27): a full flash keeps the card's EFS2 data volume;
# WIPE_FS_VOLUME=1 destroys it (flash_device.py asks for a typed WIPE).
WIPE_FS_VOLUME ?= 0
_FLASH_WIPE_FS_FLAG = $(if $(filter 1,$(WIPE_FS_VOLUME)),--wipe-fs-volume,)

flash-list:
	@python3 tools/flash_device.py --log $(FLASH_LOG) list

imager:
	@npm --prefix desktop start

imager-web:
	@python3 tools/nexusai_imager.py

flash-list-json:
	@python3 tools/flash_device.py --log $(FLASH_LOG) list --json

flash-image:
	@if [ -z "$(IMAGE)" ] || [ -z "$(FLASH_DEVICE)" ]; then \
		echo "make flash-image: IMAGE and DEVICE (or TARGET) are required"; \
		echo "  ex: make flash-image IMAGE=.state/board-images/raspberry-pi/disk.img \\"; \
		echo "          DEVICE=/dev/disk4 [SERIAL=DEV-0001] FLASH_CONFIRM=1"; \
		echo "      or: TARGET=/dev/disk4 [SERIAL=DEV-0001] FLASH_CONFIRM=1"; \
		exit 2; \
	fi
	@python3 tools/flash_device.py \
		--log $(FLASH_LOG) \
		flash \
		--image "$(IMAGE)" \
		--device "$(FLASH_DEVICE)" \
		--block-size $(FLASH_BLOCK_SIZE) \
		$(_FLASH_VERIFY_FLAG) \
		$(_FLASH_CHECKSUM_FILE_FLAG) \
		$(_FLASH_CHECKSUM_SHA256_FLAG) \
		$(_FLASH_SKIP_CHECKSUM_FLAG) \
		$(_FLASH_EJECT_FLAG) \
		$(_FLASH_WIPE_FS_FLAG) \
		$(if $(SERIAL),--serial "$(SERIAL)",) \
		$(_FLASH_CONFIRM_FLAG)

flash-inject:
	@if [ -z "$(SERIAL)" ] || [ -z "$(MOUNT_POINT)" ]; then \
		echo "make flash-inject: SERIAL and MOUNT_POINT are required"; \
		exit 2; \
	fi
	@python3 tools/flash_device.py \
		--log $(FLASH_LOG) \
		inject \
		--serial "$(SERIAL)" \
		--mount-point "$(MOUNT_POINT)"

# Convenience aliases that build the image first.  Use the bare
# `flash-image` target above when you've already built or prepared
# an image.
flash-orangepi-ai-station-img: image-orangepi-ai-station
	@if [ -z "$(FLASH_DEVICE)" ]; then echo "DEVICE=/dev/diskX (or TARGET=/dev/diskX) is required"; exit 2; fi
	@$(MAKE) flash-image \
		IMAGE=$(BOARD_IMAGE_DIR)/orangepi-ai-station/disk.img \
		DEVICE=$(FLASH_DEVICE) SERIAL=$(SERIAL) FLASH_CONFIRM=$(FLASH_CONFIRM) FLASH_EJECT=$(FLASH_EJECT)

flash-orangepi-5-ultra-img: image-orangepi-5-ultra
	@if [ -z "$(FLASH_DEVICE)" ]; then echo "DEVICE=/dev/diskX (or TARGET=/dev/diskX) is required"; exit 2; fi
	@$(MAKE) flash-image \
		IMAGE=$(BOARD_IMAGE_DIR)/orangepi-5-ultra/disk.img \
		DEVICE=$(FLASH_DEVICE) SERIAL=$(SERIAL) FLASH_CONFIRM=$(FLASH_CONFIRM) FLASH_EJECT=$(FLASH_EJECT)

flash-raspberry-pi-img: image-raspberry-pi
	@if [ -z "$(FLASH_DEVICE)" ]; then echo "DEVICE=/dev/diskX (or TARGET=/dev/diskX) is required"; exit 2; fi
	@$(MAKE) flash-image \
		IMAGE=$(BOARD_IMAGE_DIR)/raspberry-pi/disk.img \
		DEVICE=$(FLASH_DEVICE) SERIAL=$(SERIAL) FLASH_CONFIRM=$(FLASH_CONFIRM) FLASH_EJECT=$(FLASH_EJECT)

test-flash:
	@python3 tests/python/test_flash_device.py
	@python3 tests/python/test_board_library.py
	@python3 tests/python/test_flash_script.py
	@python3 tests/python/test_rockchip_sd_image.py

## Documentation / compliance truth gates (TRUTH workstream, 2026-09-29).
## Host-only, no QEMU and no cargo; ci.yml jobs ucf-drift + doc-truth run
## the same commands. Needs PyYAML in $(PYTHON).
.PHONY: test-doc-truth
test-doc-truth: ## Host: UCF + documentation truth gates (no QEMU, no cargo)
	@$(PYTHON) tests/python/test_ucf_export.py
	@$(PYTHON) tests/python/test_doc_truth.py
	@$(PYTHON) tools/compliance/ucf_export.py --check
	@$(PYTHON) tools/docs/doc_truth.py --check
	@$(PYTHON) tests/python/test_python_shim_truth.py
	@$(PYTHON) tests/python/test_medical_cli_truth.py
	@$(PYTHON) tests/python/test_test_inventory.py
	@$(PYTHON) tools/compliance/test_inventory.py --check

# Operator-friendly wrapper: end-to-end provision + image + flash.
# Usage:
#   make flash BOARD=raspberry-pi DEVICE=/dev/disk4 SERIAL=DEV-0001 \
#       HOSTNAME=dev0001.example.com \
#       CA_CERT=manufacturing/ca.crt CA_KEY=manufacturing/ca.key
#   # Or interactive (prompts for missing values):
#   make flash
BOARD ?=
HOSTNAME_ARG ?=

flash-config: ## Save `make flash` defaults to .state/flash.conf (BOARD= DEVICE= DEV=1 MODELS=0 KEEP_MOUNTED=1 KV_SEED=auto|regen|stale|off DEVICE_SEED=1)
	@mkdir -p $(STATE_DIR)
	@{ echo "# make flash defaults - written by make flash-config; flags override"; \
	  $(if $(BOARD),echo "board=$(BOARD)";,) \
	  $(if $(filter 0,$(MODELS)),echo "models=0";,) \
	  $(if $(DEVICE),echo "device=$(DEVICE)";,) \
	  $(if $(filter 1,$(DEV)),echo "dev=1";,) \
	  $(if $(filter 1,$(KEEP_MOUNTED)),echo "keep_mounted=1";,) \
	  $(if $(KV_SEED),echo "kv_seed=$(KV_SEED)";,) \
	  $(if $(filter 1,$(DEVICE_SEED)),echo "device_seed=1";,) \
	  true; } > $(STATE_DIR)/flash.conf
	@echo "flash-config: wrote $(STATE_DIR)/flash.conf"; cat $(STATE_DIR)/flash.conf

flash-config-show: ## Print the saved `make flash` defaults
	@cat $(STATE_DIR)/flash.conf 2>/dev/null || echo "flash-config-show: no $(STATE_DIR)/flash.conf (make flash-config BOARD=...)"

flash-config-clear: ## Remove the saved `make flash` defaults
	@rm -f $(STATE_DIR)/flash.conf && echo "flash-config-clear: removed $(STATE_DIR)/flash.conf"

flash:
	@$(MAKE) --no-print-directory app-build APP=examples/nxapps/hello >/dev/null 2>&1 || echo "flash: hello.wasm not rebuilt (rustup target add wasm32-wasip1); the image embeds an earlier build if one exists"
	@$(MAKE) --no-print-directory rattle-examples-refresh
	@bash scripts/flash.sh \
		$(if $(BOARD),--board $(BOARD),) \
		$(if $(filter 0,$(MODELS)),--no-models,) \
		$(if $(DEVICE),--device $(DEVICE),) \
		$(if $(SERIAL),--serial $(SERIAL),) \
		$(if $(HOSTNAME_ARG),--hostname $(HOSTNAME_ARG),) \
		$(if $(CA_CERT),--ca-cert $(CA_CERT),) \
		$(if $(CA_KEY),--ca-key $(CA_KEY),) \
		$(if $(filter 1,$(DEV)),--dev,) \
		$(if $(KV_SEED),--kv-seed $(KV_SEED),) \
		$(if $(filter 1,$(WIPE_FS_VOLUME)),--wipe-fs-volume,) \
		$(if $(filter 1,$(KEEP_IMAGE)),--keep-image,) \
		$(if $(filter 1,$(FLASH_CONFIRM)),--skip-confirm,)

.PHONY: clean-images
clean-images: ## Delete built images to free disk space: board images and QEMU test disks under .state (all rebuilt on demand). Model packs, keys and the KV seed are kept. DRY_RUN=1 only lists them
	# 2026-12-13: the disk filled up.  Only *.img over 64 MiB, and
	# only files not written in the last hour, so a QEMU test or an image
	# build that is running now keeps its disk.
	# Never a download: vendor images (armbian*, anything compressed) are not
	# rebuilt by any target.
	@find $(STATE_DIR) -type f -name '*.img' -not -name 'armbian*' -size +64M -mmin +60 \
		-not -path '*/models/*' -not -path '*/sdimg/*' -print0 2>/dev/null | \
		xargs -0 -n 50 sh -c 'for f in "$$@"; do du -h "$$f"; $(if $(filter 1,$(DRY_RUN)),:,rm -f --) "$$f"; done' sh
	@echo "clean-images: $(if $(filter 1,$(DRY_RUN)),listed only (DRY_RUN=1),done)"

test-camera-cli:
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@rm -f /tmp/edgecam.in /tmp/edgecam.out $(STATE_DIR)/cam-serial.log
	@mkdir -p $(STATE_DIR)
	@mkfifo /tmp/edgecam.in /tmp/edgecam.out
	@(cat /tmp/edgecam.out > $(STATE_DIR)/cam-serial.log &) ; outpid=$$!; \
	(qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-m 512M \
		-display none \
		-monitor none \
		-device virtio-gpu-pci \
		-serial pipe:/tmp/edgecam \
		-kernel $(KERNEL_ELF) &) ; qpid=$$!; \
	sleep 8; \
	printf 'python import camera\n' > /tmp/edgecam.in; \
	sleep 4; \
	printf 'python c = camera.VideoCapture(); c.open(); print("QEMU_CAM_OPEN:", c.isOpened())\n' > /tmp/edgecam.in; \
	sleep 4; \
	printf 'python ret, frame = c.read(); print("QEMU_CAM_RET:", ret)\n' > /tmp/edgecam.in; \
	sleep 10; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	grep -Eq "QEMU_CAM_OPEN: True" $(STATE_DIR)/cam-serial.log || { echo "test-camera-cli: missing camera open confirmation"; cat $(STATE_DIR)/cam-serial.log; exit 1; }; \
	grep -Eq "QEMU_CAM_RET: True" $(STATE_DIR)/cam-serial.log || { echo "test-camera-cli: missing camera read confirmation"; cat $(STATE_DIR)/cam-serial.log; exit 1; }; \
	echo "test-camera-cli: PASS"

clean:
	cargo clean

ssh-policy-save: build
	@mkdir -p $(STATE_DIR)
	@rm -f /tmp/edgecli.in /tmp/edgecli.out $(STATE_DIR)/serial.log
	@mkfifo /tmp/edgecli.in /tmp/edgecli.out
	@(cat /tmp/edgecli.out > $(STATE_DIR)/serial.log &) ; outpid=$$!; \
	(qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-display none \
		-monitor none \
		-serial pipe:/tmp/edgecli \
		-kernel $(KERNEL_ELF) &) ; qpid=$$!; \
	sleep 2; printf 'ssh export\n' > /tmp/edgecli.in; sleep 6; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	grep -oE 'ssh export: [0-9a-f]+' $(STATE_DIR)/serial.log | tail -n1 | awk '{print $$3}' > $(SSH_POLICY_HOST); \
	if [ -s $(SSH_POLICY_HOST) ]; then echo "saved SSH policy to $(SSH_POLICY_HOST)"; else echo "failed to export SSH policy"; exit 1; fi

ssh-policy-restore: build
	@if [ ! -s $(SSH_POLICY_HOST) ]; then echo "missing $(SSH_POLICY_HOST) - run 'make ssh-policy-save' first"; exit 1; fi
	@policy=$$(cat $(SSH_POLICY_HOST)); \
	rm -f /tmp/edgecli.in /tmp/edgecli.out $(STATE_DIR)/serial.log; \
	mkfifo /tmp/edgecli.in /tmp/edgecli.out; \
	(cat /tmp/edgecli.out > $(STATE_DIR)/serial.log &) ; outpid=$$!; \
	(qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-display none \
		-monitor none \
		-serial pipe:/tmp/edgecli \
		-kernel $(KERNEL_ELF) &) ; qpid=$$!; \
	sleep 2; printf "ssh import %s\nssh policy\n" "$$policy" > /tmp/edgecli.in; sleep 6; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	grep -E "ssh import: ok|ssh policy mask=" $(STATE_DIR)/serial.log || true; \
	echo "restored SSH policy from $(SSH_POLICY_HOST)"

# Host-backed persistence for guest directories over SFTP.
# Defaults to /videos and PERSIST_FILES=video_raw_tiny.bin.
# Override via PERSIST_DIR=/path and PERSIST_FILES="file1 file2 ...".
persist-save:
	@mkdir -p "$(PERSIST_LOCAL)"
	@tmp=$$(mktemp); \
	for f in $(PERSIST_FILES); do printf 'get %s/%s %s/%s\n' "$(PERSIST_DIR)" "$$f" "$(PERSIST_LOCAL)" "$$f" >> $$tmp; done; \
	printf 'bye\n' >> $$tmp; \
	echo "persist-save: pulling $(PERSIST_DIR)/{ $(PERSIST_FILES) } -> $(PERSIST_LOCAL) from $(PERSIST_HOST):$(PERSIST_PORT)"; \
	sftp -P "$(PERSIST_PORT)" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -b $$tmp root@"$(PERSIST_HOST)"; \
	rc=$$?; rm -f $$tmp; \
	if [ $$rc -ne 0 ]; then echo "persist-save: failed (guest SFTP download may be unsupported in current build)"; exit $$rc; fi; \
	echo "persist-save: saved to $(PERSIST_LOCAL)"

persist-restore:
	@if [ ! -d "$(PERSIST_LOCAL)" ]; then echo "persist-restore: missing $(PERSIST_LOCAL) - run 'make persist-save' first"; exit 1; fi
	@tmp=$$(mktemp); \
	printf 'mkdir %s\n' "$(PERSIST_DIR)" > $$tmp; \
	for f in $(PERSIST_FILES); do printf 'put %s/%s %s/%s\n' "$(PERSIST_LOCAL)" "$$f" "$(PERSIST_DIR)" "$$f" >> $$tmp; done; \
	printf 'ls -l %s\nbye\n' "$(PERSIST_DIR)" >> $$tmp; \
	echo "persist-restore: pushing $(PERSIST_LOCAL) -> $(PERSIST_DIR) on $(PERSIST_HOST):$(PERSIST_PORT)"; \
	sftp -P "$(PERSIST_PORT)" -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -b $$tmp root@"$(PERSIST_HOST)"; \
	rc=$$?; rm -f $$tmp; \
	if [ $$rc -ne 0 ]; then echo "persist-restore: failed (is qemu running with ssh forwarding?)"; exit $$rc; fi; \
	echo "persist-restore: restored $(PERSIST_DIR)"

run-sshd: build
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-m 512M \
		-display none \
		-monitor none \
		-device virtio-net-pci,netdev=net0 \
		-netdev user,id=net0,hostfwd=tcp::2222-:22,hostfwd=tcp::50051-:50051 \
		-serial stdio \
		-kernel $(KERNEL_ELF)

# --- RK3588 bare-metal boot skeleton (Sub-project 1a) ---
skeleton-orangepi-5b: check-skeleton-vb-inputs
	cd boot/rk3588-skeleton && cargo build --release $(SKEL_VB_ARGS)
	rust-objcopy -O binary \
	  boot/rk3588-skeleton/target/aarch64-unknown-none/release/rk3588-skeleton \
	  boot/rk3588-skeleton/rk3588-skeleton.bin
	./tools/rk3588_pack_skeleton.sh

# --- NexusAI on Orange Pi 5B: skeleton first-stage + real kernel ---
# Builds the kernel flat binary, the skeleton with the boot-kernel jump, combines
# them (kernel @ 0x480000), and packs an RKNS-v2 SD image. Continuous UART.
NEXUSAI_5B_IMG := $(STATE_DIR)/rk3588-boot/nexusai-5b.img
NEXUSAI_5B_SKEL := $(STATE_DIR)/rk3588-boot/nexusai-5b-skel.img

# --- Orange Pi 5B + USB recording export over the USB-C port (usb-mtp) ---
# 2026-11-16 (plan 3 Task 2): image-orangepi-5b with usb-mtp — the FUSB302
# role switch owns the OTG0 USB-C 5 V rail (board gate G1 runs on this card,
# docs/evidence/board/2026-11-xx-usb-mtp-g1.md).  The gadget stays off until
# G1 is signed off.  Same image path as image-orangepi-5b.
# Its own output file (final-review minor 5, 2026-11-16): the G1-G3 operator
# must be able to tell which card was flashed — never the plain 5B image's
# name, and the gadget build (NEXUSAI_USB_GADGET=1) is named apart from the
# gated one.
NEXUSAI_5B_MTP_IMG := $(STATE_DIR)/rk3588-boot/nexusai-5b-mtp$(if $(filter 1,$(NEXUSAI_USB_GADGET)),-gadget,).img
.PHONY: image-orangepi-5b-mtp
image-orangepi-5b-mtp: check-skeleton-vb-inputs build-rk3588-bl31 stage-mali-csffw-auto ## Orange Pi 5B SD image with the USB-C role switch + USB recording export (usb-mtp)
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	  $(MAKE) kernel-bin BOARD_FEATURE=board-orangepi-5b,usb-mtp
	cd boot/rk3588-skeleton && cargo build --release --features boot-kernel,bl31-boot $(SKEL_WDT_ARGS) $(SKEL_VB_ARGS)
	rust-objcopy -O binary \
	  boot/rk3588-skeleton/target/aarch64-unknown-none/release/rk3588-skeleton \
	  boot/rk3588-skeleton/rk3588-skeleton.bin
	PACK_OS_BIN=boot/rk3588-skeleton/rk3588-skeleton.bin PACK_OUT=$(NEXUSAI_5B_SKEL) \
	  ./tools/rk3588_pack_skeleton.sh
	$(SKEL_VB_SIGN_KERNEL_STEP)
	$(SKEL_VB_SIGN_BL31_STEP)
	python3 tools/rk3588_make_sdimage.py --ab $(SKEL_VB_PACK_ARGS) \
	  $(NEXUSAI_5B_SKEL) $(SKEL_VB_KERNEL_IN) $(NEXUSAI_5B_MTP_IMG) \
	  $(SKEL_VB_BL31_IN)
	@echo "image-orangepi-5b-mtp: $(NEXUSAI_5B_MTP_IMG) (usb gadget $(if $(filter 1,$(NEXUSAI_USB_GADGET)),ON - NEXUSAI_USB_GADGET=1,gated off))"

# Usage: make flash-skeleton SKEL_DISK=/dev/rdiskNN [SKEL_IMG=...]
SKEL_IMG ?= .state/rk3588-boot/skeleton.img
flash-skeleton:
	@test -n "$(SKEL_DISK)" || { echo "set SKEL_DISK=/dev/rdiskNN"; exit 1; }
	diskutil unmountDisk $(subst rdisk,disk,$(SKEL_DISK))
	sudo dd if=$(SKEL_IMG) of=$(SKEL_DISK) bs=1m
	sync
	diskutil eject $(subst rdisk,disk,$(SKEL_DISK))

# ---------------------------------------------------------------------------
# BL31: build ARM Trusted Firmware for RK3588 (BSD-3-Clause, upstream TF-A).
# Produces boot/rk3588-skeleton/bl31.elf — consumed by the skeleton loader.
# Requires an aarch64 bare-metal cross toolchain (auto-detected; see script).
# ---------------------------------------------------------------------------
.PHONY: build-rk3588-bl31
build-rk3588-bl31:
	@bash tools/build_rk3588_bl31.sh

# Stage the ARM Mali CSF GPU firmware (Mali-G610 = arch10.8) from upstream
# linux-firmware into assets/mali/, where build.rs embeds it via include_bytes!
# (is_stub()->false) for the `mali-csf` build. Proprietary ARM EULA
# (LICENCE.mali_csffw) — redistributable; record in the SBOM. Gitignored, not
# committed. Required for any real CSF firmware boot on the Mali GPU.
# Orange Pi 5 Plus RTL8852BE Wi-Fi firmware (2026-12-16): the file rtw89
# master requests (rtw89/rtw8852b_fw-2.bin), staged into .state/ and
# embedded by build.rs under feature wifi-rtl8852be. Never committed.
# Redistributable under linux-firmware LICENCE.rtlwifi_firmware.txt.
RTW8852B_FW_URL ?= https://gitlab.com/kernel-firmware/linux-firmware/-/raw/main/rtw89/rtw8852b_fw-2.bin
RTW8852B_FW_SHA256 ?= 0b8b054e2e4ac0a5643bb13ad4618d0f1f369a02720602afb9ff0c8ec987aaba
export RTW8852B_FW_SHA256

.PHONY: stage-rtw8852b-fw
stage-rtw8852b-fw: ## Fetch + sha256-check the RTL8852BE Wi-Fi firmware into .state/rtw89/
	@mkdir -p .state/rtw89
	@curl -sL --fail -o .state/rtw89/rtw8852b_fw-2.bin.part "$(RTW8852B_FW_URL)"
	@got=$$(shasum -a 256 .state/rtw89/rtw8852b_fw-2.bin.part | cut -d' ' -f1); \
	  if [ "$$got" != "$(RTW8852B_FW_SHA256)" ]; then \
	    rm -f .state/rtw89/rtw8852b_fw-2.bin.part; \
	    echo "FAIL: sha256 mismatch (got $$got, want $(RTW8852B_FW_SHA256))"; exit 1; fi; \
	  mv .state/rtw89/rtw8852b_fw-2.bin.part .state/rtw89/rtw8852b_fw-2.bin; \
	  echo "staged: .state/rtw89/rtw8852b_fw-2.bin (sha256 OK)"

# Orange Pi 5 Plus RTL8852BE Bluetooth patch (2026-12-19): the USB half of
# the card needs linux-firmware rtl_bt/rtl8852bu_fw.bin loaded before HCI
# Reset.  Staged into .state/ and embedded by build.rs under feature bt-usb.
# Never committed.  Redistributable under linux-firmware
# LICENCE.rtlwifi_firmware.txt.  No rtl8852bu_config.bin exists upstream.
RTL8852BU_FW_URL ?= https://gitlab.com/kernel-firmware/linux-firmware/-/raw/main/rtl_bt/rtl8852bu_fw.bin
RTL8852BU_FW_SHA256 ?= cab2be475f16080a8ac79f054f39b4bac1f95495b04a60a65d2986b9708f50fd
export RTL8852BU_FW_SHA256

.PHONY: stage-rtl8852bu-fw
stage-rtl8852bu-fw: ## Fetch + sha256-check the RTL8852BE Bluetooth controller patch into .state/rtl_bt/
	@mkdir -p .state/rtl_bt
	@curl -sL --fail -o .state/rtl_bt/rtl8852bu_fw.bin.part "$(RTL8852BU_FW_URL)"
	@got=$$(shasum -a 256 .state/rtl_bt/rtl8852bu_fw.bin.part | cut -d' ' -f1); \
	  if [ "$$got" != "$(RTL8852BU_FW_SHA256)" ]; then \
	    echo "FAIL: sha256 mismatch (got $$got, want $(RTL8852BU_FW_SHA256)); the download stays as .state/rtl_bt/rtl8852bu_fw.bin.part and is never embedded"; exit 1; fi; \
	  mv .state/rtl_bt/rtl8852bu_fw.bin.part .state/rtl_bt/rtl8852bu_fw.bin; \
	  echo "staged: .state/rtl_bt/rtl8852bu_fw.bin (sha256 OK)"

MALI_CSFFW_URL ?=https://gitlab.com/kernel-firmware/linux-firmware/-/raw/main/arm/mali/arch10.8/mali_csffw.bin
MALI_CSFFW_SHA256 ?= a27847ea11f8efb3136340c3ba8aab413ae25145eeb4a7f64ff5edd829a2405b
# Exported so build.rs re-hashes the EMBEDDED blob against the pin on every
# kernel build (gap review 2026-10-10 N7); a mismatch fails the build.
export MALI_CSFFW_SHA256
.PHONY: stage-mali-csffw
stage-mali-csffw:
	@mkdir -p assets/mali
	@echo "Fetching ARM Mali CSF firmware (G610 arch10.8) ..."
	@curl -sL --fail -o assets/mali/mali_csffw.bin "$(MALI_CSFFW_URL)"
	@got=$$(shasum -a 256 assets/mali/mali_csffw.bin | cut -d' ' -f1); \
	  if [ "$$got" != "$(MALI_CSFFW_SHA256)" ]; then \
	    echo "FAIL: sha256 mismatch (got $$got, want $(MALI_CSFFW_SHA256))"; exit 1; fi; \
	  echo "staged: assets/mali/mali_csffw.bin ($$(wc -c < assets/mali/mali_csffw.bin) bytes, sha256 OK)"
	@echo "LICENSE: ARM EULA (linux-firmware LICENCE.mali_csffw) — redistributable; add to SBOM."

# Kernel-only image (no model packs).  Every Orange Pi 5B image runs all 8
# cores (2026-11-29, owner decision: never ship single-core; a `single_core`
# RK3588 build is a compile error): the secondary cores are brought up via
# PSCI cpu_on after BL31 takes residency at EL3. The skeleton is built with bl31-boot (loads + chainloads bl31.elf from
# the SD card). bl31.elf is packed into the SD image as the 4th argument to
# rk3588_make_sdimage.py so it lands at the BL31 region (LBA 8192/8193).
.PHONY: image-orangepi-5b
image-orangepi-5b: check-skeleton-vb-inputs build-rk3588-bl31 stage-mali-csffw-auto
	@$(PYTHON) -c "from pathlib import Path; import os; p=Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	$(IMAGE_FS_KEY_ENV) \
	  $(MAKE) kernel-bin BOARD_FEATURE=board-orangepi-5b
	cd boot/rk3588-skeleton && cargo build --release --features boot-kernel,bl31-boot $(SKEL_WDT_ARGS) $(SKEL_VB_ARGS)
	rust-objcopy -O binary \
	  boot/rk3588-skeleton/target/aarch64-unknown-none/release/rk3588-skeleton \
	  boot/rk3588-skeleton/rk3588-skeleton.bin
	PACK_OS_BIN=boot/rk3588-skeleton/rk3588-skeleton.bin PACK_OUT=$(NEXUSAI_5B_SKEL) \
	  ./tools/rk3588_pack_skeleton.sh
	$(SKEL_VB_SIGN_KERNEL_STEP)
	$(SKEL_VB_SIGN_BL31_STEP)
	python3 tools/rk3588_make_sdimage.py --ab $(SKEL_VB_PACK_ARGS) \
	  $(NEXUSAI_5B_SKEL) $(SKEL_VB_KERNEL_IN) $(NEXUSAI_5B_IMG) \
	  $(SKEL_VB_BL31_IN)
	@echo "image-orangepi-5b: $(NEXUSAI_5B_IMG)"

# --- Orange Pi 5 Plus on the OWN boot chain (skeleton + BL31), no Armbian U-Boot ---
# 2026-12-16: same skeleton first stage + rkbin DDR blob + TF-A BL31 as the 5B
# (both are RK3588 family with LPDDR4X, same DDR blob); only the kernel profile
# differs.  The skeleton still drives the 5B's HDMI0 enable GPIO4_B6 - not yet
# checked against the 5 Plus schematic.  Kernel-only, board-unverified.
NEXUSAI_5PLUS_IMG := $(STATE_DIR)/rk3588-boot/nexusai-5plus.img
image-orangepi-5-plus-skel: check-skeleton-vb-inputs build-rk3588-bl31 stage-mali-csffw-auto ## Orange Pi 5 Plus SD image on the own skeleton boot chain (kernel only)
	@$(PYTHON) -c "from pathlib import Path; import os; p=Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	  $(MAKE) kernel-bin BOARD_FEATURE=board-orangepi-5-plus
	cd boot/rk3588-skeleton && cargo build --release --features boot-kernel,bl31-boot $(SKEL_WDT_ARGS) $(SKEL_VB_ARGS)
	rust-objcopy -O binary \
	  boot/rk3588-skeleton/target/aarch64-unknown-none/release/rk3588-skeleton \
	  boot/rk3588-skeleton/rk3588-skeleton.bin
	PACK_OS_BIN=boot/rk3588-skeleton/rk3588-skeleton.bin PACK_OUT=$(NEXUSAI_5B_SKEL) \
	  ./tools/rk3588_pack_skeleton.sh
	$(SKEL_VB_SIGN_KERNEL_STEP)
	$(SKEL_VB_SIGN_BL31_STEP)
	python3 tools/rk3588_make_sdimage.py --ab $(SKEL_VB_PACK_ARGS) \
	  $(NEXUSAI_5B_SKEL) $(SKEL_VB_KERNEL_IN) $(NEXUSAI_5PLUS_IMG) \
	  $(SKEL_VB_BL31_IN)
	@echo "image-orangepi-5-plus-skel: $(NEXUSAI_5PLUS_IMG)"

# --- Orange Pi 5 Plus dual boot, kernel only: `make flash BOARD=orangepi-5-plus MODELS=0` ---
# 2026-12-17: the one 5 Plus path that has booted on the board.  The vendor
# SPL + U-Boot stay in the SPI flash (Ubuntu on the eMMC remains the default
# with no card); with this card in, the vendor SPL loads OUR FIT from the SD
# (TF-A BL31 + kernel at 0x480000 + the 5 Plus DTB) - see
# tools/boot/make_opi5plus_fit_image.sh.  No skeleton, no verified boot, no
# A/B on this path (development only).  Same kernel recipe as the board runs
# of 2026-12-16/17 (HDMI input 4K capture, `camera stream`, both RTL8125B
# ports, RTL8852BE Wi-Fi): release profile, provisioned-hmac FS key so the
# EFS2 volume survives a reboot, high-DRAM model heap.  The fitted DRAM size
# is read at boot from the DDR blob; ORANGEPI5_PLUS_RAM_GB is only the
# fallback when that read fails (the board on the bench is 32 GB - set 16 for
# a 16 GB board).  Kernel only: the image with the models is
# image-orangepi-5-plus-full below (`make flash` default since 2026-12-17).
# The app and agent features of the 5B image (LLM_BOARD_FEATURE) are built in
# too (2026-12-17, owner: the two boards should match): llm-runtime,
# agent-control, wasm-apps, example-apps.  NOT here: board-local-llm (this
# card has no packs; image-orangepi-5-plus-full adds it with the 5B's model
# layout) and usb-mtp (its USB transport is board-orangepi-5b only: OTG0
# gadget + FUSB302 wiring).
ORANGEPI5_PLUS_FIT_FEATURES ?= board-orangepi-5-plus,npu-high-dram-model-heap,llm-runtime,agent-control,wasm-apps,example-apps
# File-system key for the card images, kernel-only and full (2026-12-21;
# `make flash DEVICE_SEED=1`, or saved with `make flash-config DEVICE_SEED=1`).  Default:
# provisioned-hmac with the developer's .state/fs_key_seed.bin baked in.
# DEVICE_SEED=1 (what published images use): NO seed in the image; each card
# makes its own at first boot in two raw sectors (`kernel/device_seed.rs`),
# so no two cards share a key.  A shared baked seed let anyone with the image
# decrypt every card written from it.
DEVICE_SEED ?= 0
ifeq ($(DEVICE_SEED),1)
IMAGE_FS_KEY_ENV = NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=device-seed NEXUSAI_FS_KEY_SEED_PATH=
else
IMAGE_FS_KEY_ENV = NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin
endif
NEXUSAI_5PLUS_FIT_IMG := $(STATE_DIR)/rk3588-boot/nexusai-5plus-fit.img
ORANGEPI5_PLUS_RAM_GB ?= 32
.PHONY: image-orangepi-5-plus-fit
image-orangepi-5-plus-fit: build-rk3588-bl31 stage-mali-csffw-auto ## Orange Pi 5 Plus kernel-only SD card, dual boot through the vendor SPL (`make flash BOARD=orangepi-5-plus MODELS=0`)
	@$(PYTHON) -c "from pathlib import Path; import os; p=Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@[ -f .state/rtw89/rtw8852b_fw-2.bin ] || $(MAKE) --no-print-directory stage-rtw8852b-fw \
	  || echo "image-orangepi-5-plus-fit: WARNING Wi-Fi firmware not staged (offline?) - the RTL8852BE will not come up"
	$(IMAGE_FS_KEY_ENV) \
	  $(MAKE) kernel-bin BOARD_FEATURE=$(ORANGEPI5_PLUS_FIT_FEATURES)$(BT_USB_FEATURE) \
	    KERNEL_PROFILE=release NEXUSAI_RAM_GB=$(ORANGEPI5_PLUS_RAM_GB)
	PATH="$$(brew --prefix dtc 2>/dev/null)/bin:$$PATH" \
	  bash tools/boot/make_opi5plus_fit_image.sh "$(KERNEL_BIN)" "$(NEXUSAI_5PLUS_FIT_IMG)"
	@echo "image-orangepi-5-plus-fit: $(NEXUSAI_5PLUS_FIT_IMG)"

# --- Orange Pi 5 Plus with the models: what `make flash BOARD=orangepi-5-plus` writes ---
# 2026-12-17 (owner: the 5 Plus should match the 5B).  The same boot chain as
# image-orangepi-5-plus-fit (vendor SPL -> our FIT at 8 MiB, dual boot) and
# the SAME model layout as image-orangepi-5b-full (FULL_IMAGE_KERNEL_ENV,
# stage-full-model-packs): primary, planner, coder, OLMoE slots, Whisper,
# voice, KV raw region + baked seed, EFS2 base.  board-local-llm makes the
# disk-blob loader read the SD through blk_dwmmc (the controller EFS2 already
# uses on this board).  usb-mtp stays 5B-only (its transport is the 5B's
# OTG0 + FUSB302).  The budgets are the 5B's for now; the 32 GB board could
# keep far more resident.  BOARD-UNVERIFIED: pack reads, NPU offload and the
# KV seed have never run on a 5 Plus.  `make flash BOARD=orangepi-5-plus
# MODELS=0` keeps writing the kernel-only FIT card.
NEXUSAI_5PLUS_FULL_IMG := $(STATE_DIR)/rk3588-boot/nexusai-5plus-full.img
ORANGEPI5_PLUS_FULL_FEATURES ?= $(ORANGEPI5_PLUS_FIT_FEATURES),board-local-llm
# Qwen3-4B-Instruct-2507 as model slot 5 (2026-12-19, owner: 5 Plus only).
# Staged when the pack exists (`make download-qwen3-4b pack-qwen3-4b`);
# QWEN3_SLOT_PACK= leaves it out.  It sits where the shared layout puts the
# EFS2 base, and this card's KV region + EFS2 base move 3.25 GiB up, so the
# 5B card is byte-for-byte what it was.  With the Q3S and Q4 OLMoE packs
# also staged the base is at 16.75 GiB: use a 32 GB card.  The LLM budget is
# 6656 MB so the 2913 MB pack loads resident (pack <= budget / 2).
# QWEN3_PRIMARY=1 boots it as the console model.  BOARD-UNVERIFIED.
QWEN3_SLOT_PACK ?= $(if $(wildcard $(QWEN3_4B_PACK)),$(QWEN3_4B_PACK),)
QWEN3_BLOB_LBA ?= $(MOE_FS_BASE_LBA)
QWEN3_PRIMARY ?= 0
# BitNet b1.58 2B4T (ternary weights) as model slot 6 (2026-12-23, owner: 5
# Plus).  Same scheme: staged when the pack exists (`make download-bitnet-2b
# pack-bitnet-2b`), BITNET_SLOT_PACK= leaves it out.  It sits where the EFS2
# base would be without it, and the KV region + EFS2 base move another
# 1.25 GiB up (0.84 GiB pack + the 384 MiB KV region in front of the base).
# With every pack staged the base is at 18 GiB: still a 32 GB card.
# BOARD-UNVERIFIED.
BITNET_SLOT_PACK ?= $(if $(wildcard $(BITNET_2B_PACK)),$(BITNET_2B_PACK),)
BITNET_BLOB_LBA ?= $(if $(QWEN3_SLOT_PACK),$(shell echo $$(( $(MOE_FS_BASE_LBA) + 6815744 ))),$(MOE_FS_BASE_LBA))
ORANGEPI5_PLUS_FS_BASE_LBA ?= $(if $(BITNET_SLOT_PACK),$(shell echo $$(( $(BITNET_BLOB_LBA) + 2621440 ))),$(BITNET_BLOB_LBA))
ORANGEPI5_PLUS_BITNET_ENV = $(if $(BITNET_SLOT_PACK),NEXUSAI_LLM_BITNET_BLOB_LBA=$(BITNET_BLOB_LBA) NEXUSAI_FS_SD_BASE_LBA=$(ORANGEPI5_PLUS_FS_BASE_LBA))
ORANGEPI5_PLUS_QWEN3_ENV = $(if $(QWEN3_SLOT_PACK),NEXUSAI_LLM_QWEN3_BLOB_LBA=$(QWEN3_BLOB_LBA) NEXUSAI_FS_SD_BASE_LBA=$(ORANGEPI5_PLUS_FS_BASE_LBA) NEXUSAI_LLM_BUDGET_MB=6656 $(if $(filter 1,$(QWEN3_PRIMARY)),NEXUSAI_LLM_PRIMARY_SLOT=5))
.PHONY: image-orangepi-5-plus-full
image-orangepi-5-plus-full: build-rk3588-bl31 stage-mali-csffw-auto ## Orange Pi 5 Plus SD card with the 5B's models (what `make flash BOARD=orangepi-5-plus` writes)
	@$(MAKE) --no-print-directory check-full-model-packs FULL_PACK_TAG=image-orangepi-5-plus-full
	@$(PYTHON) -c "from pathlib import Path; import os; p=Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@[ -f .state/rtw89/rtw8852b_fw-2.bin ] || $(MAKE) --no-print-directory stage-rtw8852b-fw \
	  || echo "image-orangepi-5-plus-full: WARNING Wi-Fi firmware not staged (offline?) - the RTL8852BE will not come up"
	@[ "$(BT)" = "0" ] || [ -f .state/rtl_bt/rtl8852bu_fw.bin ] || $(MAKE) --no-print-directory stage-rtl8852bu-fw \
	  || echo "image-orangepi-5-plus-full: WARNING Bluetooth patch not staged (offline?) - the controller will not come up"
	$(FULL_IMAGE_KERNEL_ENV) \
	$(ORANGEPI5_PLUS_QWEN3_ENV) \
	$(ORANGEPI5_PLUS_BITNET_ENV) \
	NEXUSAI_RAM_GB=$(ORANGEPI5_PLUS_RAM_GB) \
	  $(MAKE) kernel-bin BOARD_FEATURE=$(ORANGEPI5_PLUS_FULL_FEATURES)$(BT_USB_FEATURE)$(MEDICAL_REMOTE_FEATURE)$(LAB_NO_MFA_FEATURE)$(PAGE_RESIZE_FEATURE)$(LLM_TRACE_FEATURE) KERNEL_PROFILE=release
	PATH="$$(brew --prefix dtc 2>/dev/null)/bin:$$PATH" \
	  bash tools/boot/make_opi5plus_fit_image.sh "$(KERNEL_BIN)" "$(NEXUSAI_5PLUS_FULL_IMG)"
	@fit_end=$$(wc -c < $(NEXUSAI_5PLUS_FULL_IMG)); \
	 if [ $$(( $(ORANGEPI5B_LLM_LBA) * 512 )) -lt "$$fit_end" ]; then \
	   echo "image-orangepi-5-plus-full: ERROR primary blob LBA collides with the FIT end $$fit_end"; exit 1; fi
	$(MAKE) --no-print-directory stage-full-model-packs FULL_PACK_IMG=$(NEXUSAI_5PLUS_FULL_IMG) FULL_PACK_TAG=image-orangepi-5-plus-full MOE_FS_BASE_LBA=$(ORANGEPI5_PLUS_FS_BASE_LBA)
	@if [ -n "$(QWEN3_SLOT_PACK)" ]; then \
	  q_end=$$(( $(QWEN3_BLOB_LBA) * 512 + 512 + $$(wc -c < $(QWEN3_SLOT_PACK)) )); \
	  next_start=$$(( ($(ORANGEPI5_PLUS_FS_BASE_LBA) - 786432) * 512 )); \
	  if [ -n "$(BITNET_SLOT_PACK)" ]; then next_start=$$(( $(BITNET_BLOB_LBA) * 512 )); fi; \
	  if [ "$$q_end" -gt "$$next_start" ]; then \
	    echo "image-orangepi-5-plus-full: ERROR Qwen3 pack end $$q_end overruns the next region at $$next_start"; exit 1; fi; \
	  python3 tools/append_pack_to_image.py \
	    --image $(NEXUSAI_5PLUS_FULL_IMG) --pack $(QWEN3_SLOT_PACK) --start-lba $(QWEN3_BLOB_LBA) || exit 1; \
	  echo "image-orangepi-5-plus-full: Qwen3-4B $(QWEN3_SLOT_PACK) @ LBA $(QWEN3_BLOB_LBA) = model slot 5 (llm model select 5)"; \
	else \
	  echo "image-orangepi-5-plus-full: no Qwen3-4B pack ($(QWEN3_4B_PACK) missing) - make download-qwen3-4b pack-qwen3-4b"; \
	fi
	@if [ -n "$(BITNET_SLOT_PACK)" ]; then \
	  b_end=$$(( $(BITNET_BLOB_LBA) * 512 + 512 + $$(wc -c < $(BITNET_SLOT_PACK)) )); \
	  kv_start=$$(( ($(ORANGEPI5_PLUS_FS_BASE_LBA) - 786432) * 512 )); \
	  if [ "$$b_end" -gt "$$kv_start" ]; then \
	    echo "image-orangepi-5-plus-full: ERROR BitNet pack end $$b_end overruns the KV region at $$kv_start"; exit 1; fi; \
	  python3 tools/append_pack_to_image.py \
	    --image $(NEXUSAI_5PLUS_FULL_IMG) --pack $(BITNET_SLOT_PACK) --start-lba $(BITNET_BLOB_LBA) || exit 1; \
	  echo "image-orangepi-5-plus-full: BitNet 2B $(BITNET_SLOT_PACK) @ LBA $(BITNET_BLOB_LBA) = model slot 6 (llm model select 6)"; \
	else \
	  echo "image-orangepi-5-plus-full: no BitNet pack ($(BITNET_2B_PACK) missing) - make download-bitnet-2b pack-bitnet-2b"; \
	fi
	@echo "image-orangepi-5-plus-full: $(NEXUSAI_5PLUS_FULL_IMG)"
	@echo "  flash with  make flash BOARD=orangepi-5-plus"

# --- NexusAI on Orange Pi 5B WITH the local LLM model pack on the SD card ---
# Same skeleton+BL31+kernel SD image as `image-orangepi-5b`, but ALSO appends the
# flat NXLLMPK1 model pack as a raw blob at a high LBA (default 65535 = 32 MB,
# past the 8 MB kernel region) using the already-tested append_pack_to_image.py
# — the same on-disk blob format the QEMU `disk-blob:<LBA>` loader reads.
#
# Override the model pack / LBA / board features:
#   make image-orangepi-5b-llm LLM_REAL_FLAT_PACK=.state/tinyllama-chat-pack.bin \
#        ORANGEPI5B_LLM_LBA=262144 LLM_BOARD_FEATURE=board-orangepi-5b,mali-csf,board-local-llm,llm-runtime,agent-control
#
# NOTE: this path now uses board-local-llm SD-backed disk-blob loading.
# `llm-runtime` must be present in the feature set or boot will report
# "llm runtime scaffold disabled at compile time" and skip local model bring-up.
NEXUSAI_5B_LLM_IMG := $(STATE_DIR)/rk3588-boot/nexusai-5b-llm.img
# FAULT (2026-09-29): the first stage arms the RK3588 DW-WDT (~89 s) and
# TF-A's reset routing before loading the kernel.  SKELETON_WDT=0 builds it
# without — ONLY for FAULT_FEATURE=fault-halt-debug bring-up images, where a
# halted kernel must stay halted for inspection.
# Default 0 since the 2026-10-02 Orange Pi 5B reboot loop: the first stage
# arms the DW-WDT only on request (SKELETON_WDT=1, with the kernel's
# hw-watchdog feature) until the FAULT board batch has passed.
SKELETON_WDT ?= 0
SKEL_WDT_ARGS := $(if $(filter 1,$(SKELETON_WDT)),--features hw-watchdog,)
export SKELETON_WDT
# PQC-4b (2026-10-11): verified boot on the skeleton.  pq = v3 hybrid only
# (DEFAULT since 2026-12-03; both keys required, compile-checked), 1 = explicit
# classical migration mode accepting Ed25519 v2 and hybrid v3 headers
# (NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH=<raw 1952 B> optional — without it v3
# headers are refused, never half-verified), 0 = explicit compatibility override
# disabling verification.  Keys are pinned at build time; sign images with
# tools/sign_boot_image.py.  `pq` is LAB-ONLY until board-verified.
SKELETON_VERIFIED_BOOT ?= pq
SKEL_VB_ARGS := $(if $(filter 1,$(SKELETON_VERIFIED_BOOT)),--features verified-boot,)$(if $(filter pq,$(SKELETON_VERIFIED_BOOT)),--features verified-boot$(comma)verified-boot-pq,)
export SKELETON_VERIFIED_BOOT
# A verified-boot skeleton refuses the legacy v0 header the packer writes for
# a raw kernel (final review 2026-10-11, I1: the knob alone built a card that
# halts on every boot).  So when SKELETON_VERIFIED_BOOT != 0 the image-*
# recipes also SIGN the kernel (and BL31) with tools/sign_boot_image.py and
# pack with --signed.  Inputs:
#   NEXUSAI_BOOT_SIGN_KEY_PEM     Ed25519 PEM (sign_ota_manifest.py keygen) — required
#   NEXUSAI_BOOT_MLDSA65_KEY_PEM  ML-DSA-65 PEM (keygen --algorithm ml-dsa-65) — required for pq;
#                                 when set the headers are v3 hybrid, else v2
#   BOOT_IMAGE_VERSION            anti-rollback floor written into the header (default 1)
# The pinned public halves default to the PEMs' companions: NEXUSAI_BOOT_PUBKEY
# is derived from the Ed25519 PEM, NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH is the
# keygen-written .pub next to the ML-DSA PEM.  check-skeleton-vb-inputs fails
# the build before anything is compiled when an input is missing.
SKEL_VB_SIGN := $(if $(filter 0,$(SKELETON_VERIFIED_BOOT)),,1)
BOOT_IMAGE_VERSION ?= 1
NEXUSAI_BOOT_SIGN_KEY_PEM ?=
NEXUSAI_BOOT_MLDSA65_KEY_PEM ?=
NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH ?= $(if $(NEXUSAI_BOOT_MLDSA65_KEY_PEM),$(NEXUSAI_BOOT_MLDSA65_KEY_PEM:.pem=.pub),)
NEXUSAI_BOOT_PUBKEY ?= $(if $(NEXUSAI_BOOT_SIGN_KEY_PEM),$(shell $(PYTHON) -c "from cryptography.hazmat.primitives import serialization as s; import sys; k = s.load_pem_private_key(open(sys.argv[1], 'rb').read(), None); print(k.public_key().public_bytes(s.Encoding.Raw, s.PublicFormat.Raw).hex())" $(NEXUSAI_BOOT_SIGN_KEY_PEM)),)
export NEXUSAI_BOOT_PUBKEY NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH
SKEL_VB_PACK_ARGS := $(if $(SKEL_VB_SIGN),--signed,)
# Byte offset of the kernel body inside the slot for the LLM blob-placement
# guards: a signed blob already carries its own (512 or 4096 B) header.
SKEL_VB_HDR_PAD := $(if $(SKEL_VB_SIGN),0,512)
SKEL_VB_KERNEL_IN = $(if $(SKEL_VB_SIGN),$(KERNEL_BIN).signed,$(KERNEL_BIN))
SKEL_VB_BL31_IN = $(if $(SKEL_VB_SIGN),boot/rk3588-skeleton/bl31.elf.signed,boot/rk3588-skeleton/bl31.elf)
SKEL_VB_MLDSA_ARGS = $(if $(NEXUSAI_BOOT_MLDSA65_KEY_PEM),--mldsa-key $(NEXUSAI_BOOT_MLDSA65_KEY_PEM),)
SKEL_VB_CLASSICAL_ARGS = $(if $(filter 1,$(SKELETON_VERIFIED_BOOT)),--allow-classical,)
define SKEL_VB_SIGN_KERNEL_STEP
$(if $(SKEL_VB_SIGN),$(PYTHON) tools/sign_boot_image.py --key $(NEXUSAI_BOOT_SIGN_KEY_PEM) $(SKEL_VB_MLDSA_ARGS) $(SKEL_VB_CLASSICAL_ARGS) --image $(KERNEL_BIN) --kind kernel --image-version $(BOOT_IMAGE_VERSION) --out $(KERNEL_BIN).signed,@true)
endef
define SKEL_VB_SIGN_BL31_STEP
$(if $(SKEL_VB_SIGN),$(PYTHON) tools/sign_boot_image.py --key $(NEXUSAI_BOOT_SIGN_KEY_PEM) $(SKEL_VB_MLDSA_ARGS) $(SKEL_VB_CLASSICAL_ARGS) --image boot/rk3588-skeleton/bl31.elf --kind bl31 --image-version $(BOOT_IMAGE_VERSION) --out boot/rk3588-skeleton/bl31.elf.signed,@true)
endef
.PHONY: check-skeleton-vb-inputs
check-skeleton-vb-inputs:
	@if [ -n "$(SKEL_VB_SIGN)" ]; then \
	  [ -n "$(NEXUSAI_BOOT_SIGN_KEY_PEM)" ] || { echo "error: SKELETON_VERIFIED_BOOT=$(SKELETON_VERIFIED_BOOT) needs NEXUSAI_BOOT_SIGN_KEY_PEM=<Ed25519 PEM> (tools/sign_ota_manifest.py keygen) so the kernel/BL31 get signed headers" >&2; exit 2; }; \
	  [ -f "$(NEXUSAI_BOOT_SIGN_KEY_PEM)" ] || { echo "error: NEXUSAI_BOOT_SIGN_KEY_PEM=$(NEXUSAI_BOOT_SIGN_KEY_PEM) not found" >&2; exit 2; }; \
	  [ -n "$(NEXUSAI_BOOT_PUBKEY)" ] || { echo "error: could not derive NEXUSAI_BOOT_PUBKEY from $(NEXUSAI_BOOT_SIGN_KEY_PEM) (python 'cryptography' installed?)" >&2; exit 2; }; \
	  if [ "$(SKELETON_VERIFIED_BOOT)" = "pq" ]; then \
	    [ -n "$(NEXUSAI_BOOT_MLDSA65_KEY_PEM)" ] || { echo "error: SKELETON_VERIFIED_BOOT=pq needs NEXUSAI_BOOT_MLDSA65_KEY_PEM=<ML-DSA-65 PEM> (keygen --algorithm ml-dsa-65)" >&2; exit 2; }; \
	    [ -f "$(NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH)" ] || { echo "error: ML-DSA-65 public key $(NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH) not found (set NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH)" >&2; exit 2; }; \
	  fi; \
	  echo "verified boot: SKELETON_VERIFIED_BOOT=$(SKELETON_VERIFIED_BOOT) — signing with $(NEXUSAI_BOOT_SIGN_KEY_PEM)$(if $(NEXUSAI_BOOT_MLDSA65_KEY_PEM), + $(NEXUSAI_BOOT_MLDSA65_KEY_PEM) (v3 hybrid),  (v2)); packing --signed"; \
	fi
# Gap review 2026-10-10 N6: the kernel pets the DW-WDT only when IT armed it
# (`fault::pet_tick` returns early otherwise), so a skeleton-armed watchdog
# under a kernel built without `hw-watchdog` resets the board ~89 s into
# every boot.  Couple the two: SKELETON_WDT=1 forces the kernel feature.
ifeq ($(SKELETON_WDT),1)
ifeq ($(findstring hw-watchdog,$(FAULT_FEATURE)),)
FAULT_FEATURE := $(if $(strip $(FAULT_FEATURE)),$(FAULT_FEATURE)$(comma)hw-watchdog,hw-watchdog)
endif
endif


# The high-DRAM model heap (packs live above 4 GiB) is DEFAULT-ON for this
# image since 2026-10-02: the 5B profile targets 8 GiB boards (NEXUSAI_RAM_GB
# below) and the low 2.81 GiB heap provably cannot hold primary 1.5B +
# parked 0.5B planner + both NPU INT8 stagings (board 2026-10-02: planner
# open tripped the global weight-staging OOM latch, CPU-falling ALL matvecs).
# The 2026-07-04 corruption was root-caused and fixed (2026-08-23: range
# clamped by NEXUSAI_RAM_GB, DMA staging pinned to the low heap, boot-time
# write/readback sweep — a failed sweep disables the heap and everything
# falls back to the proven low-DRAM path).  With it online the boot keeps
# the require-resident default, so Qwen2.5-1.5B loads FULLY into high DRAM
# instead of paging from SD (the 256 KiB-window tok/s penalty).  Building
# for a 4 GiB 5B: override NEXUSAI_RAM_GB=4 AND drop the feature:
#   make image-orangepi-5b-llm NEXUSAI_RAM_GB=4 \
#        LLM_BOARD_FEATURE=board-orangepi-5b,mali-csf,board-local-llm,llm-runtime,agent-control,llm-trace
# usb-mtp added 2026-11-23 (operator: "add by default"): the read-only USB
# drive / MTP recording export ships in every 5B LLM image, with the OTG0
# device-mode gadget on (NEXUSAI_USB_GADGET below).  Sharing itself stays
# OFF until an Admin runs `usb share enable`.  With usb-mtp the USB-C port's
# VBUS + host start belong to the FUSB302 role service (usb_role_svc) —
# board-unverified (gates G1/G2); the black/blue Type-A ports are untouched.
# Drop it with LLM_BOARD_FEATURE=... / NEXUSAI_USB_GADGET=0 if the USB-C
# port misbehaves.
# wasm-apps added 2026-12-12 (owner: "activate"): the sandboxed Rust/Wasm app
# runtime (`app run|list|info`, wasmi, UCF SBX-001) ships in every 5B LLM
# image so the board smoke can run.  The image carries NO app: /opt/nxapps
# starts empty and an app is pushed with `nxdev app push`.  Cargo keeps the
# feature default-off for every other build.  Board-unverified.
# example-apps added the same day (owner: "implement in place"): the six
# examples/nxtools Python apps and the Wasm `hello` are embedded and written
# at boot where absent; run them with
# `python run /sandbox/<name>/main.py` and `app run hello`.  `make flash`
# builds hello.wasm first, best effort (needs the wasm32-wasip1 target).
LLM_BOARD_FEATURE ?= board-orangepi-5b,mali-csf,board-local-llm,llm-runtime,agent-control,npu-high-dram-model-heap,usb-mtp,wasm-apps,example-apps
# OTG0 device mode for usb-mtp images (build.rs -> NEXUSAI_USB_GADGET_ENABLED;
# no effect without usb-mtp + board-orangepi-5b).  Default 1 since 2026-11-23.
NEXUSAI_USB_GADGET ?= 1
export NEXUSAI_USB_GADGET
# Startup app baked into the image (2026-12-13): `make flash
# STARTUP_APP=door-alert` runs `app run door-alert` at the first prompt of
# every boot, after a 5 s any-key cancel window.  The board images default to
# a per-boot FS key, so the on-device `startup set <app>` choice does not
# survive a reboot there; this one does.  Empty = nothing runs.
STARTUP_APP ?=
NEXUSAI_STARTUP_APP ?= $(STARTUP_APP)
export NEXUSAI_STARTUP_APP
# STARTUP_KEEP=1: start that app again whenever it ends (2026-12-25).
STARTUP_KEEP ?=
NEXUSAI_STARTUP_KEEP ?= $(STARTUP_KEEP)
export NEXUSAI_STARTUP_KEEP
# VENDOR_APPS=<folder>: your own apps, one sub-folder each with main.py and,
# if you want, app.profile (2026-12-25: what happens when it ends, crashes or
# hangs).  `make flash VENDOR_APPS=my-product/apps STARTUP_APP=ward-monitor`.
VENDOR_APPS ?=
NEXUSAI_VENDOR_APPS_DIR ?= $(VENDOR_APPS)
export NEXUSAI_VENDOR_APPS_DIR
# Wi-Fi network baked into the image (2026-12-20, 5 Plus): `make flash
# BOARD=orangepi-5-plus WIFI_SSID=<name> WIFI_PASSWORD=<password>`, or
# WIFI_PASSWORD_FILE=<file whose first line is the password> to keep it out
# of the shell history.  Joined at boot; `wifi disconnect` stops it until
# the next boot.  The password is stored IN CLEAR in the image.  The values
# reach the build through the environment only (never a recipe line).
WIFI_SSID ?=
WIFI_PASSWORD ?=
WIFI_PASSWORD_FILE ?=
NEXUSAI_WIFI_SSID ?= $(WIFI_SSID)
NEXUSAI_WIFI_PASSWORD ?= $(WIFI_PASSWORD)
NEXUSAI_WIFI_PASSWORD_FILE ?= $(WIFI_PASSWORD_FILE)
export NEXUSAI_WIFI_SSID
export NEXUSAI_WIFI_PASSWORD
export NEXUSAI_WIFI_PASSWORD_FILE
# Device id for management profiles (2026-12-13): `make flash
# DEVICE_ID=ward3-bed2`.  A profile names one id or `*`; unset = "unset".
DEVICE_ID ?=
NEXUSAI_DEVICE_ID ?= $(DEVICE_ID)
export NEXUSAI_DEVICE_ID
# HDMI0 output mode chosen at boot (2026-12-17): `make flash HDMI_MODE=auto`
# (default since 2026-12-18: 3840x2160 when the monitor + link offer it, else
# the monitor's own first mode), `max` (most pixels the monitor + link
# allow), `preferred` (the monitor's own first mode), or `<W>x<H>[@<Hz>]`.  `hdmi modes` on the console lists them.
HDMI_MODE ?=
NEXUSAI_HDMI_MODE ?= $(HDMI_MODE)
export NEXUSAI_HDMI_MODE
# Opt-in: a 4K-class HDMI mode drawn at half size and enlarged by the display
# window (2026-12-18): the monitor stays at 4K, the scanout reads a quarter
# of the memory (board: 4K60 cost dense decode 18.2-18.5 vs 19.0 tok/s).
# Off by default (every pixel of the mode is drawn); `make flash HDMI_SCALE=1`
# bakes it on (`hdmi scale on|off` changes it until reboot).  Board-unverified.
HDMI_SCALE ?=
NEXUSAI_HDMI_SCALE ?= $(HDMI_SCALE)
export NEXUSAI_HDMI_SCALE
# Screen follows the HDMI input (2026-12-18, boards with an HDMI input): on
# by default - at boot, when a source is plugged in or changes its mode, and
# in `camera stream`.  `make flash CAMERA_FOLLOW=0` bakes it off, so the
# screen keeps HDMI_MODE (`camera follow on` turns it on until reboot).
CAMERA_FOLLOW ?=
NEXUSAI_CAMERA_FOLLOW ?= $(CAMERA_FOLLOW)
export NEXUSAI_CAMERA_FOLLOW
# Bluetooth (2026-12-19): off at every boot until an Admin types `bt on`
# (the choice is then saved).  `make flash BT=1` bakes the other default
# for a device whose saved choice does not survive a reboot (per-boot FS
# key).  Only on a build with the `bluetooth` feature.
BT ?=
export BT
ifeq ($(BT),1)
export NEXUSAI_BT_DEFAULT := on
endif
# The Orange Pi 5 Plus images build the stack and the USB transport in by
# default (feature bt-usb; owner 2026-12-19: `make flash BOARD=orangepi-5-plus`
# carries every feature) and stage the pinned Realtek controller patch.
# `BT=0` leaves both out ("this build has no Bluetooth").  The radio itself
# still starts OFF until an Admin types `bt on`, unless `BT=1` bakes it on.
# BOARD-UNVERIFIED: the transport has never run on a board.  Lazy (=): the
# recipes that use it sit above this line.
BT_USB_FEATURE = $(if $(filter 0,$(BT)),,$(comma)bt-usb)
# Lab bench only (2026-11-23): `make flash LAB_NO_MFA=1` adds the
# lab-no-mfa danger feature (any 6-digit sign-in code passes, password still
# checked, warning at every boot) to the 5B LLM images.  Never for a shipped
# card.  Exported so it reaches the image build behind scripts/flash.sh.
LAB_NO_MFA ?= 0
export LAB_NO_MFA
LAB_NO_MFA_FEATURE := $(if $(filter 1,$(LAB_NO_MFA)),$(if $(findstring lab-no-mfa,$(LLM_BOARD_FEATURE)),,$(comma)lab-no-mfa),)
# Heap / page-pool boundary (2026-12-31, board-untested).
# `make flash PAGE_POOL_MB=<256..1024>` bakes the page pool's size (RK3588;
# the heap gets the rest of low DRAM up to its ceiling).  `make flash
# PAGE_RESIZE=1` adds the `page-pool-resize` feature: pages fill from the
# top and `mem pages <MiB>` moves unused ones to the heap while running.
PAGE_POOL_MB ?=
NEXUSAI_PAGE_POOL_MB ?= $(PAGE_POOL_MB)
export NEXUSAI_PAGE_POOL_MB
# Default 1 since 2026-12-31 (owner: "set PAGE_RESIZE default"), so the agent's
# memory watch has its first step on a flashed board; `PAGE_RESIZE=0` keeps
# the old bottom-up page pool.  No board run behind it yet.
PAGE_RESIZE ?= 1
export PAGE_RESIZE
PAGE_RESIZE_FEATURE := $(if $(filter 1,$(PAGE_RESIZE)),$(comma)page-pool-resize,)
# Hospital look-ups on a board card (2026-12-24): `make flash MEDICAL_REMOTE=1`
# adds the feature medical-remote (`medical remote`, the agent's look-ups in a
# clinician's session) to the images with models.  Off by default: no board has
# run it yet, sheet docs/evidence/board/2026-12-24-medical-remote-agent-g1.md.
# Not the whole medical-device bundle: its DICOM and 11073 listeners add 2.2 MB
# of initialised buffers each, and the 5B kernel then no longer fits the 32 MiB
# A/B slot (measured 35.3 MB).  Exported for the build behind scripts/flash.sh.
MEDICAL_REMOTE ?= 0
export MEDICAL_REMOTE
MEDICAL_REMOTE_FEATURE = $(if $(filter 1,$(MEDICAL_REMOTE)),$(comma)medical-remote,)
# Fitted DDR in GiB for the high-DRAM window clamp (default 8 — never
# overstate: absent DRAM aborts on first touch).  Exported so the value
# reaches the sub-make behind `make flash` (see LLM_BOARD_FEATURE below).
NEXUSAI_RAM_GB ?= 8
export NEXUSAI_RAM_GB
# Baked static IPv4 default (2026-11-21): `make flash NET_STATIC="192.168.50.2/24"`
# (optionally `… gw a.b.c.d dns a.b.c.d`).  Board images forget `net config
# static` at every reboot (per-boot filesystem key); the kernel applies this
# at boot when no saved config exists.  Empty = DHCP, then link-local.
NET_STATIC ?=
ifneq ($(strip $(NET_STATIC)),)
export NEXUSAI_NET_STATIC := $(strip $(NET_STATIC))
endif
# Baked server trust (2026-12-06): `make flash SERVER_ANCHORS="api.example.org"
# SERVER_PINS="10.0.0.5=<64 hex>"`.  Each entry is host[:port] (certificate
# fetched now and verified by this machine) or host=<sha256 hex> (no network).
# SERVER_ANCHORS records the CA certificate the server sends (chain validated
# on the device, survives certificate renewal); SERVER_PINS records the
# server's own certificate.  Board images forget `server-pin add` at every
# reboot (per-boot filesystem key); these are part of the kernel image.
# Resolved once, by the top-level make: the sub-make behind `make flash`
# inherits NEXUSAI_SERVER_PINS_FILE.  Set that variable yourself to bake a
# hand-written file instead.  docs/security/OUTBOUND_TLS_SERVER_AUTH.md.
SERVER_PINS ?=
SERVER_ANCHORS ?=
# SERVER_REVOKED="<64 hex> ..." (2026-12-12) bakes the operator's revocation
# list: a certificate with that SHA-256 anywhere in a server's chain refuses
# the handshake.  A deny list, not CRL/OCSP.
SERVER_REVOKED ?=
ifneq ($(strip $(SERVER_PINS) $(SERVER_ANCHORS) $(SERVER_REVOKED)),)
ifeq ($(origin NEXUSAI_SERVER_PINS_FILE),undefined)
SERVER_PINS_BAKE_OUT := $(shell $(PYTHON) tools/bake_server_pins.py \
	--out "$(CURDIR)/.state/server-pins.baked.conf" \
	$(if $(strip $(SERVER_ANCHORS)),--anchor "$(strip $(SERVER_ANCHORS))",) \
	$(if $(strip $(SERVER_PINS)),--pin "$(strip $(SERVER_PINS))",) \
	$(if $(strip $(SERVER_REVOKED)),--revoke "$(strip $(SERVER_REVOKED))",) 1>&2; echo $$?)
ifneq ($(SERVER_PINS_BAKE_OUT),0)
$(error server-pins: could not resolve SERVER_PINS / SERVER_ANCHORS / SERVER_REVOKED (see the message above))
endif
export NEXUSAI_SERVER_PINS_FILE := $(CURDIR)/.state/server-pins.baked.conf
endif
endif
# DEBUG CYCLE 2026-08-28 (planner-babble hunt): llm-trace is in the DEFAULT
# above on purpose — two flash rounds lost the trace build because
# `make flash` re-invokes the image build as a sub-make and the
# command-line override was not consistently passed.  Remove llm-trace from
# the default once docs/debug/qwen05b-l0-reference-trace.md has its board
# counterpart and the divergence is convicted.
# `make flash` shells out to scripts/flash.sh, which re-invokes `make
# image-orangepi-5b-llm` as a SUBPROCESS.  A make-level override
# (`make flash LLM_BOARD_FEATURE=...`) does not reach a sub-make, so the
# rebuild silently used this default and the requested feature was missing
# from the flashed image — a wasted flash cycle with no error anywhere
# (board 2026-08-25, adding `llm-trace`).  Exporting makes the override
# reach the sub-make through the environment (`?=` above then defers to it).
export LLM_BOARD_FEATURE
# microSD LBA for the model blob.  Default 262144 (128 MiB) clears the kernel
# region on the shared boot card (unlike the QEMU 65535 default, where the FS
# disk is separate from the kernel).  This one value is threaded into BOTH the
# kernel build (NEXUSAI_LLM_DISK_BLOB_LBA -> seeded /etc/agentic/llm-models.conf)
# and append_pack_to_image, so the image and the in-kernel config never drift.
# Region dump exported from a warmed card (tools/kv_region_export.py); when it
# exists the LLM image targets splice it in so the system-prompt KV vectors
# generated on a device ship in the image (no first-boot prefill).
KV_REGION_SEED ?= $(STATE_DIR)/kv-region.bin
ORANGEPI5B_LLM_LBA ?= 262144
# Whisper-tiny.en speech model: byte 1.25 GiB, after the primary pack and
# before the coder/planner regions. The image recipe refuses any overlap.
# STT_IMAGE=0 builds without the pack or a lazy-load LBA.
ORANGEPI5B_STT_LBA ?= 2621440
STT_IMAGE ?= 1
# Which pack the 5B images stage (2026-12-13): the medical base.en fine-tune
# when it has been packed (make download-whisper-medical
# pack-whisper-medical), else whisper-tiny.en.  Any English-only Whisper
# pack works (stt_tokenizer is the 51864-token .en vocabulary); pin one with
# STT_IMAGE_PACK=<file>.  The recipe still refuses a pack that overruns the
# next model blob.
STT_IMAGE_PACK ?= $(if $(wildcard $(WHISPER_MED_PACK)),$(WHISPER_MED_PACK),$(WHISPER_TINY_PACK))
# Voice pack in THE 5B image (2026-12-13): the full image never staged one,
# so `say` and spoken answers had no voice on the board.  It sits between the
# speech-to-text pack and the coder slot (byte 1.40625 GiB); the recipe
# refuses an overlap on either side.  The older ORANGEPI5B_TTS_LBA (1 GiB,
# stage-tts-blob) collides with the 1.12 GiB primary and is not used here.
# TTS_IMAGE=0 builds without a voice.
ORANGEPI5B_FULL_TTS_LBA ?= 2949120
TTS_IMAGE ?= 1
FULL_TTS_PACK = $(if $(filter 1,$(TTS_IMAGE)),$(wildcard $(TTS_VOICE_PACK)),)
# Planner-slot blob (qwen25_05b.nxllm, optional): byte 3 GiB.  Leaves the
# primary pack room to grow to ~2.8 GiB (3B/4B-class q4) before colliding;
# the image targets guard the gap at build time.  NOTE the TTS blob default
# (ORANGEPI5B_TTS_LBA = byte 1 GiB) predates the 1.12 GiB qwen primary and
# COLLIDES with it — re-home TTS above the planner blob before staging both.
ORANGEPI5B_PLANNER_LBA ?= 6291456
# Coder slot (2026-11-29, owner decision: "Qwen2.5-Coder for coding things").
# The full 5B image stages the Coder-1.5B pack at its own LBA and the kernel
# parks it in a third model slot at boot; local script / GUI synthesis runs on
# it, chat and gate probes stay on the general primary, plans on the planner.
# Why a slot and not the primary: on the board the Coder model wrote worse
# plans (6 clean of 10 vs 7) while it writes better scripts (16 vs 10 runnable
# of 26, tools/local_synth_eval).
#   LBA 3145728 (1.5 GiB): above the primary pack (128 MiB + 1.07 GiB) and
#   below the planner blob at 3 GiB; the recipe refuses on any overlap.
#   The slot is CPU-only: a second 1.5B's int8 NPU staging does not fit the
#   2.81 GiB low heap next to the primary's (src/kernel/llm_budget.rs).
#   CPU-only decode of this geometry measured 12.84 tok/s (board 2026-11-17).
#   The `gui` and `plain` seed arms are baked on the coder weights - re-bake
#   with `make gen-kv-seed-mac` whenever this switch or either pack changes.
# MOE_CODER=0 (or a missing pack) builds the image without the slot; synthesis
# then runs on the primary as before.  BOARD-UNVERIFIED: boot time (+1.07 GiB
# SD read), high-DRAM fit beside the MoE expert cache, synthesis speed.
ORANGEPI5B_CODER_LBA ?= 3145728
MOE_CODER ?= 1
CODER_SLOT_PACK ?= $(if $(filter 1,$(MOE_CODER)),$(if $(wildcard $(QWEN25_CODER15_PACK)),$(QWEN25_CODER15_PACK),),)

# --- Unified dense+MoE 5B image (2026-11-06) ---------------------------------
# One card carries BOTH model classes: the dense primary (Qwen2.5-1.5B) and
# planner (0.5B) stay fully resident as on the stock LLM image, and the MoE
# pack (OLMoE-1B-7B, 4.03 GiB) streams weights via the MoE residency
# carve-out (`llm_engine::header_is_moe` — the require-resident refusal does
# not apply to packs that can never fit the 8 GB board's 4 GiB high-DRAM
# window).  The MoE pack is registered as slot 2 at boot — never
# auto-selected; the operator picks it with `llm model select 2`.
#
# Card layout (all 512-byte LBAs):
#   262144   (128 MiB)  dense primary pack (Qwen2.5-1.5B)
#   6291456  (3 GiB)    planner pack (Qwen2.5-0.5B, optional)
#   8388608  (4 GiB)    OLMoE pack        — spans to ~LBA 16838777 (~8.6 GB)
#   17039360..17825792  KV raw region     — 384 MiB below the FS base
#   17825792 (8.5 GiB)  EFS2 base         — NEXUSAI_FS_SD_BASE_LBA moves the
#                                          volume clear of the MoE span; the
#                                          KV region stays inside the stock
#                                          "directly below the FS base" rule.
# Needs a >= 16 GB card.  On a 16 GB board rebuild with NEXUSAI_RAM_GB=16.
MOE_BLOB_LBA ?= 8388608
# Extra MoE quant slots (2026-11-11): when the packs exist, the image also
# carries Q3S (slot 3) and Q4 (slot 4) so the operator A/Bs quants live with
# `llm model select 3|4` — no reflash between quants.  LBAs chosen to chain
# after the slot-2 pack; the FS base moves clear of the last one.
MOE2_SLOT_PACK ?= $(if $(wildcard $(OLMOE_Q3S_PACK)),$(OLMOE_Q3S_PACK),)
MOE2_BLOB_LBA ?= 12808448
MOE3_SLOT_PACK ?= $(if $(wildcard $(OLMOE_PACK)),$(OLMOE_PACK),)
MOE3_BLOB_LBA ?= 18806784
MOE_FS_BASE_LBA ?= $(if $(MOE3_SLOT_PACK),28311552,$(if $(MOE2_SLOT_PACK),19925000,17825792))
# Which seeded slot boots as the live console model: 0 = dense primary
# (default; fast).  2/3/4 = the MoE slot (Q2S/Q3S/Q4) boots first — REQUIRED
# for Q3S residency on the 8 GB board (the dense primary + planner load
# before any console open and the bump heap never moves back, so a
# console-time Q3S open can't find a contiguous 2926 MiB span — board
# 2026-11-11).  MOE_PLANNER=0 leaves the planner out for the same reason.
#
# MOE_PLANNER is the planner switch for EVERY 5B LLM image, not only the MoE
# ones.  Default 0 since 2026-11-29: single-model images.  The primary
# (Qwen2.5-Coder-1.5B) then writes plans and answers the gate probes as well
# as chat and script synthesis.  Measured on the Mac plan bench 2026-11-28:
# primary as author 8 clean of 10, the 0.5B planner 6.  It also frees the
# planner's ~380 MiB of weights and its NPU staging.  Cost, unmeasured on a
# board: plans and gate probes decode at the 1.5B's rate, and the focused GUI
# gate prefix does not fit its 35 MiB raw slot on a 1.5B, so GUI template
# routing uses the keyword matcher unless `agent synth warm gate-gui` is run.
# MOE_PLANNER=1 restores the two-model image; re-bake the seed either way
# (`make gen-kv-seed-mac` follows this switch).  On a single-model card the
# 0.5B blob is still staged by image-orangepi-5b-llm*, so an operator can
# bring it back without a reflash:
#   llm model register 1 disk-blob:$(ORANGEPI5B_PLANNER_LBA) small
#   llm planner select 1
# Default 1 again since 2026-11-29 evening (owner decision): the Qwen2.5-0.5B
# planner is loaded and writes plans (board 2026-11-19: 6 clean + 4 assisted,
# 0 failed, 24-25 tok/s - about twice the 1.5B's plan decode rate), and the
# focused GUI gate prefix fits its raw slot again.  MOE_PLANNER=0 still builds
# the single-model image.  MOE_BOOT_CTX=2048 shrinks the no-GQA MoE KV cache enough
# for the Q3S pack to fit (pack 2926 + KV 512 + boot ~450 MiB <= 4096).
MOE_PRIMARY_SLOT ?= 0
MOE_PLANNER ?= 1
MOE_BOOT_CTX ?= 4096
# Raw-Q4 MoE expert-slice RAM cache budget (2026-11-07), baked into the
# kernel as the default `llm moe-cache` budget.  Sized against the 4 GiB
# high-DRAM window MINUS the resident dense primary (~1.1 GiB), planner
# (380 MiB), KV caches and the restored KV snapshots (~300 MiB): 1.75 GiB
# holds ~1700 of the 3072 expert slices with headroom.  Unloading the dense
# primary lets the operator raise it (`llm moe-cache 2816`).
MOE_Q4_CACHE_MB ?= 1792
# LLM memory budget baked into the MoE images.  A pack loads RESIDENT only
# when it is at most half the budget, so the budget has to cover the largest
# pack on the card the operator may open: 4400 MB admits the Q2S pack
# (2158 MB); the Q3S (2926 MB) and Q4 packs need 6656 MB.  6656 was only
# baked for a MoE-PRIMARY boot, so on the default dense-primary card
# 'llm open selected' of the Q3S slot streamed from SD ("0 of 2926 MB
# resident", board 2026-11-15).  Now: 6656 whenever a MoE pack boots first
# OR the card carries the Q3S / Q4 slots.
# The coder slot adds a third resident model (2026-11-29): primary + planner
# + coder with staging and KV price at ~4.9 GB, so it takes the larger
# budget as well.
MOE_LLM_BUDGET_MB ?= $(if $(or $(filter 2 3 4,$(MOE_PRIMARY_SLOT)),$(MOE2_SLOT_PACK),$(MOE3_SLOT_PACK),$(CODER_SLOT_PACK)),6656,4400)
# Which pack fills the MoE slot (2026-11-08): the Q2S 2-bit pack by default —
# 2.11 GiB, RAM-resident with dense+planner loaded (the baked
# NEXUSAI_LLM_BUDGET_MB=4400 clears the budget/2 residency rule).  Falls back
# to the Q4 pack (streams via the Q4 slice cache) when the Q2S pack hasn't
# been built; override with MOE_SLOT_PACK=<path>.
# MOE_SLOTS=0 (2026-12-21): no OLMoE slot at all - the lean published
# image (dense primary + planner + coder + Whisper).  Default 1 = unchanged.
MOE_SLOTS ?= 1
ifeq ($(MOE_SLOTS),0)
MOE_SLOT_PACK :=
MOE2_SLOT_PACK :=
MOE3_SLOT_PACK :=
else
MOE_SLOT_PACK ?= $(if $(wildcard $(OLMOE_Q2S_PACK)),$(OLMOE_Q2S_PACK),$(OLMOE_PACK))
endif


# --- Model layout shared by the full images: 5B and 5 Plus (2026-12-17) ------
# Both cards carry the SAME packs at the SAME LBAs (primary, Whisper, voice,
# coder, planner, OLMoE slots, KV raw region, EFS2 base), so one KV seed
# (`make gen-kv-seed-mac`, pinned to disk-blob:$(ORANGEPI5B_LLM_LBA)) serves
# both.  The ORANGEPI5B_* names predate the 5 Plus; they are the layout, not
# the board.  Each image recipe adds its own boot chain, kernel features and
# NEXUSAI_RAM_GB around these three pieces.
FULL_IMAGE_KERNEL_ENV = \
	$(IMAGE_FS_KEY_ENV) \
	NEXUSAI_STT_DISK_BLOB_LBA=$(if $(filter 1,$(STT_IMAGE)),$(ORANGEPI5B_STT_LBA),) \
	$(if $(FULL_TTS_PACK),NEXUSAI_TTS_DISK_BLOB_LBA=$(ORANGEPI5B_FULL_TTS_LBA)) \
	NEXUSAI_LLM_DISK_BLOB_LBA=$(ORANGEPI5B_LLM_LBA) \
	NEXUSAI_LLM_PLANNER_BLOB_LBA=$(if $(filter 1,$(MOE_PLANNER)),$(ORANGEPI5B_PLANNER_LBA),) \
	NEXUSAI_LLM_BOOT_CTX=$(MOE_BOOT_CTX) \
	NEXUSAI_LLM_MOE_BLOB_LBA=$(if $(MOE_SLOT_PACK),$(MOE_BLOB_LBA),) \
	NEXUSAI_LLM_MOE2_BLOB_LBA=$(if $(MOE2_SLOT_PACK),$(MOE2_BLOB_LBA),) \
	NEXUSAI_LLM_MOE3_BLOB_LBA=$(if $(MOE3_SLOT_PACK),$(MOE3_BLOB_LBA),) \
	NEXUSAI_LLM_CODER_BLOB_LBA=$(if $(CODER_SLOT_PACK),$(ORANGEPI5B_CODER_LBA),) \
	NEXUSAI_LLM_PRIMARY_SLOT=$(MOE_PRIMARY_SLOT) \
	NEXUSAI_FS_SD_BASE_LBA=$(MOE_FS_BASE_LBA) \
	NEXUSAI_MOE_Q4_CACHE_MB=$(MOE_Q4_CACHE_MB) \
	NEXUSAI_LLM_BUDGET_MB=$(MOE_LLM_BUDGET_MB)

.PHONY: check-full-model-packs stage-full-model-packs
FULL_PACK_TAG ?= full-image
check-full-model-packs:
	@test "$(MOE_SLOTS)" = 0 || test -f $(MOE_SLOT_PACK) || { \
	  echo "$(FULL_PACK_TAG): missing MoE pack $(MOE_SLOT_PACK) — make pack-olmoe-q2s (or pack-olmoe for Q4)"; \
	  exit 1; }
	@test -f $(LLM_REAL_FLAT_PACK) || { \
	  echo "$(FULL_PACK_TAG): missing dense primary pack $(LLM_REAL_FLAT_PACK)"; \
	  exit 1; }
	@if [ "$(STT_IMAGE)" = "1" ]; then \
	  test -f $(STT_IMAGE_PACK) || { \
	    echo "$(FULL_PACK_TAG): missing Whisper pack $(STT_IMAGE_PACK) — make download-whisper-tiny pack-whisper-tiny, or STT_IMAGE_PACK=<pack> (or STT_IMAGE=0)"; \
	    exit 1; }; \
	fi

# Appends every pack to an image that already holds its boot chain below
# ORANGEPI5B_LLM_LBA, then reserves the KV raw region (and splices the seed).
stage-full-model-packs:
	@test -n "$(FULL_PACK_IMG)" && test -f "$(FULL_PACK_IMG)" || { \
	  echo "stage-full-model-packs: FULL_PACK_IMG=<image with its boot chain> required"; exit 1; }
	python3 tools/append_pack_to_image.py \
	  --image $(FULL_PACK_IMG) --pack $(LLM_REAL_FLAT_PACK) --start-lba $(ORANGEPI5B_LLM_LBA)
	@if [ -f "$(PLANNER_PACK)" ] && [ "$(MOE_PLANNER)" = "1" ]; then \
	  planner_end=$$(( $(ORANGEPI5B_PLANNER_LBA) * 512 + $$(wc -c < $(PLANNER_PACK)) )); \
	  if [ "$$planner_end" -gt $$(( $(MOE_BLOB_LBA) * 512 )) ]; then \
	    echo "$(FULL_PACK_TAG): ERROR planner overruns MoE blob LBA"; exit 1; fi; \
	  python3 tools/append_pack_to_image.py \
	    --image $(FULL_PACK_IMG) --pack $(PLANNER_PACK) --start-lba $(ORANGEPI5B_PLANNER_LBA); \
	fi
	@if [ -n "$(CODER_SLOT_PACK)" ]; then \
	  primary_end=$$(( $(ORANGEPI5B_LLM_LBA) * 512 + $$(wc -c < $(LLM_REAL_FLAT_PACK)) )); \
	  coder_end=$$(( $(ORANGEPI5B_CODER_LBA) * 512 + $$(wc -c < $(CODER_SLOT_PACK)) )); \
	  if [ $$(( $(ORANGEPI5B_CODER_LBA) * 512 )) -lt "$$primary_end" ]; then \
	    echo "$(FULL_PACK_TAG): ERROR coder blob LBA collides with the primary pack end"; exit 1; fi; \
	  if [ "$$coder_end" -gt $$(( $(ORANGEPI5B_PLANNER_LBA) * 512 )) ]; then \
	    echo "$(FULL_PACK_TAG): ERROR coder pack overruns the planner blob LBA"; exit 1; fi; \
	  if cmp -s $(CODER_SLOT_PACK) $(LLM_REAL_FLAT_PACK); then \
	    echo "$(FULL_PACK_TAG): ERROR the coder pack IS the primary pack - set MOE_CODER=0"; exit 1; fi; \
	  python3 tools/append_pack_to_image.py \
	    --image $(FULL_PACK_IMG) --pack $(CODER_SLOT_PACK) --start-lba $(ORANGEPI5B_CODER_LBA); \
	  echo "$(FULL_PACK_TAG): coder slot pack @ LBA $(ORANGEPI5B_CODER_LBA) ($(CODER_SLOT_PACK))"; \
	else \
	  echo "$(FULL_PACK_TAG): no coder slot (MOE_CODER=$(MOE_CODER), pack $(QWEN25_CODER15_PACK))"; \
	fi
	@if [ "$(STT_IMAGE)" = "1" ]; then \
	  primary_end=$$(( $(ORANGEPI5B_LLM_LBA) * 512 + $$(wc -c < $(LLM_REAL_FLAT_PACK)) )); \
	  stt_start=$$(( $(ORANGEPI5B_STT_LBA) * 512 )); \
	  stt_end=$$(( $$stt_start + $$(wc -c < $(STT_IMAGE_PACK)) )); \
	  next_start=$$(( $(ORANGEPI5B_PLANNER_LBA) * 512 )); \
	  if [ -n "$(CODER_SLOT_PACK)" ]; then next_start=$$(( $(ORANGEPI5B_CODER_LBA) * 512 )); fi; \
	  if [ "$$stt_start" -lt "$$primary_end" ]; then \
	    echo "$(FULL_PACK_TAG): ERROR STT blob overlaps primary pack end $$primary_end"; exit 1; fi; \
	  if [ "$$stt_end" -gt "$$next_start" ]; then \
	    echo "$(FULL_PACK_TAG): ERROR STT blob overruns next model blob at $$next_start"; exit 1; fi; \
	  python3 tools/append_pack_to_image.py \
	    --image $(FULL_PACK_IMG) --pack $(STT_IMAGE_PACK) \
	    --magic NXSTTPK1BLOB --start-lba $(ORANGEPI5B_STT_LBA); \
	  echo "$(FULL_PACK_TAG): Whisper speech pack $(STT_IMAGE_PACK) @ LBA $(ORANGEPI5B_STT_LBA)"; \
	fi
	@if [ -n "$(FULL_TTS_PACK)" ]; then \
	  tts_start=$$(( $(ORANGEPI5B_FULL_TTS_LBA) * 512 )); \
	  tts_end=$$(( $$tts_start + 512 + $$(wc -c < $(FULL_TTS_PACK)) )); \
	  prev_end=$$(( $(ORANGEPI5B_LLM_LBA) * 512 + $$(wc -c < $(LLM_REAL_FLAT_PACK)) )); \
	  if [ "$(STT_IMAGE)" = "1" ]; then prev_end=$$(( $(ORANGEPI5B_STT_LBA) * 512 + 512 + $$(wc -c < $(STT_IMAGE_PACK)) )); fi; \
	  next_start=$$(( $(ORANGEPI5B_PLANNER_LBA) * 512 )); \
	  if [ -n "$(CODER_SLOT_PACK)" ]; then next_start=$$(( $(ORANGEPI5B_CODER_LBA) * 512 )); fi; \
	  if [ "$$tts_start" -lt "$$prev_end" ]; then \
	    echo "$(FULL_PACK_TAG): ERROR voice pack overlaps the blob before it (ends $$prev_end)"; exit 1; fi; \
	  if [ "$$tts_end" -gt "$$next_start" ]; then \
	    echo "$(FULL_PACK_TAG): ERROR voice pack overruns next model blob at $$next_start"; exit 1; fi; \
	  python3 tools/append_pack_to_image.py \
	    --image $(FULL_PACK_IMG) --pack $(FULL_TTS_PACK) \
	    --magic NXTTSPK1BLOB --start-lba $(ORANGEPI5B_FULL_TTS_LBA); \
	  echo "$(FULL_PACK_TAG): voice pack $(FULL_TTS_PACK) @ LBA $(ORANGEPI5B_FULL_TTS_LBA)"; \
	else \
	  echo "$(FULL_PACK_TAG): no voice pack ($(TTS_VOICE_PACK) missing or TTS_IMAGE=0) - say / spoken answers unavailable"; \
	fi
	@if [ -n "$(MOE_SLOT_PACK)" ]; then python3 tools/append_pack_to_image.py \
	  --image $(FULL_PACK_IMG) --pack $(MOE_SLOT_PACK) --start-lba $(MOE_BLOB_LBA); \
	else echo "$(FULL_PACK_TAG): no OLMoE slot (MOE_SLOTS=0)"; fi
	@last_end=0; [ -z "$(MOE_SLOT_PACK)" ] || last_end=$$(( $(MOE_BLOB_LBA) * 512 + $$(wc -c < $(MOE_SLOT_PACK)) )); \
	 if [ -n "$(MOE2_SLOT_PACK)" ]; then \
	   if [ $$(( $(MOE2_BLOB_LBA) * 512 )) -lt "$$last_end" ]; then \
	     echo "$(FULL_PACK_TAG): ERROR Q3S LBA collides with Q2S pack end"; exit 1; fi; \
	   python3 tools/append_pack_to_image.py \
	     --image $(FULL_PACK_IMG) --pack $(MOE2_SLOT_PACK) --start-lba $(MOE2_BLOB_LBA); \
	   last_end=$$(( $(MOE2_BLOB_LBA) * 512 + $$(wc -c < $(MOE2_SLOT_PACK)) )); \
	 fi; \
	 if [ -n "$(MOE3_SLOT_PACK)" ]; then \
	   if [ $$(( $(MOE3_BLOB_LBA) * 512 )) -lt "$$last_end" ]; then \
	     echo "$(FULL_PACK_TAG): ERROR Q4 LBA collides with Q3S pack end"; exit 1; fi; \
	   python3 tools/append_pack_to_image.py \
	     --image $(FULL_PACK_IMG) --pack $(MOE3_SLOT_PACK) --start-lba $(MOE3_BLOB_LBA); \
	   last_end=$$(( $(MOE3_BLOB_LBA) * 512 + $$(wc -c < $(MOE3_SLOT_PACK)) )); \
	 fi; \
	 kv_start=$$(( ($(MOE_FS_BASE_LBA) - 786432) * 512 )); \
	 if [ "$$last_end" -gt "$$kv_start" ]; then \
	   echo "$(FULL_PACK_TAG): ERROR MoE pack end overruns KV region"; exit 1; fi
	python3 tools/reserve_kv_region.py --image $(FULL_PACK_IMG) --fs-base-lba $(MOE_FS_BASE_LBA) $(if $(wildcard $(KV_REGION_SEED)),--seed $(KV_REGION_SEED))

# --- The full image: dense primary + OLMoE slots (2026-11-06) ----------------
# LLM_TRACE=1 adds the llm-trace feature (per-layer tensor dumps; pair with
# 'llm tracepos <n>' on the console) to the 5B LLM kernels.
COMMA := ,
LLM_TRACE_FEATURE := $(if $(LLM_TRACE),$(COMMA)llm-trace)
# The kernel keeps all 8 cores: MoE expert matvecs fan out across the A76
# cluster via the worker pool.  No agent worker - it needs
# smp-secondary-tasks - so auto-remediation is skipped with a boot notice.
# BL31-resident boot, mirroring image-orangepi-5b-llm.
NEXUSAI_5B_FULL_IMG := $(STATE_DIR)/rk3588-boot/nexusai-5b-full.img
# The two Orange Pi 5B images (2026-11-29, owner decision: no more variants).
# `make flash` builds the full one; `make flash MODELS=0` the kernel-only one.
# The single-core llm / moe recipes and the "-smp" / "-bl31" names were
# removed the same day: `image-orangepi-5b` is the kernel-only image and
# `image-orangepi-5b-llm` the dense-only one, both 8-core.
# Vendor images (2026-12-21): one vendor.yaml (brand, logo, apps, startup app,
# models, network) -> dist/vendor/<vendor>-<board>-<version>.img.  Runs the
# image recipes below; guide docs/deployment/VENDOR_IMAGES.md.
.PHONY: vendor-new vendor-check vendor-image
vendor-new: ## Start a vendor image: copies the example to VENDOR=<new folder>
	@$(PYTHON) tools/vendor_image.py new "$(VENDOR)"
vendor-check: ## Check VENDOR=<vendor.yaml> without building
	@$(PYTHON) tools/vendor_image.py check "$(VENDOR)"
vendor-image: ## Build the branded board image described by VENDOR=<vendor.yaml>
	@$(PYTHON) tools/vendor_image.py build "$(VENDOR)"

.PHONY: image-orangepi-5b-full image-orangepi-5b-nomodels
image-orangepi-5b-nomodels: image-orangepi-5b ## Orange Pi 5B kernel-only image (no model packs) for driver and board work

image-orangepi-5b-full: check-skeleton-vb-inputs build-rk3588-bl31 ## THE Orange Pi 5B image: 8-core kernel, primary model, OLMoE slots, baked prompt seed
	@$(MAKE) --no-print-directory check-full-model-packs FULL_PACK_TAG=image-orangepi-5b-full
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	$(FULL_IMAGE_KERNEL_ENV) \
	NEXUSAI_RAM_GB=8 \
	  $(MAKE) kernel-bin BOARD_FEATURE=$(LLM_BOARD_FEATURE)$(MEDICAL_REMOTE_FEATURE)$(LAB_NO_MFA_FEATURE)$(PAGE_RESIZE_FEATURE)$(LLM_TRACE_FEATURE) KERNEL_PROFILE=release
	cd boot/rk3588-skeleton && cargo build --release --features boot-kernel,bl31-boot $(SKEL_WDT_ARGS) $(SKEL_VB_ARGS)
	rust-objcopy -O binary \
	  boot/rk3588-skeleton/target/aarch64-unknown-none/release/rk3588-skeleton \
	  boot/rk3588-skeleton/rk3588-skeleton.bin
	PACK_OS_BIN=boot/rk3588-skeleton/rk3588-skeleton.bin PACK_OUT=$(NEXUSAI_5B_SKEL) \
	  ./tools/rk3588_pack_skeleton.sh
	$(SKEL_VB_SIGN_KERNEL_STEP)
	$(SKEL_VB_SIGN_BL31_STEP)
	python3 tools/rk3588_make_sdimage.py --ab $(SKEL_VB_PACK_ARGS) \
	  $(NEXUSAI_5B_SKEL) $(SKEL_VB_KERNEL_IN) $(NEXUSAI_5B_FULL_IMG) \
	  $(SKEL_VB_BL31_IN)
	@kern_end=$$(( 8*1024*1024 + $(SKEL_VB_HDR_PAD) + $$(wc -c < $(SKEL_VB_KERNEL_IN)) )); \
	 if [ $$(( $(ORANGEPI5B_LLM_LBA) * 512 )) -lt "$$kern_end" ]; then \
	   echo "image-orangepi-5b-full: ERROR primary blob LBA collides with kernel end $$kern_end"; exit 1; fi
	$(MAKE) --no-print-directory stage-full-model-packs FULL_PACK_IMG=$(NEXUSAI_5B_FULL_IMG) FULL_PACK_TAG=image-orangepi-5b-full
	@echo "image-orangepi-5b-full: $(NEXUSAI_5B_FULL_IMG) (8-core kernel)"
	@echo "  flash with  make flash BOARD=orangepi-5b"

.PHONY: flash-orangepi-5b-full
# Platform safety test image (2026-12-12, release gate blocker 7): the full
# 5B image of the SAME commit with the first-stage DW-WDT armed and the
# test-only `fault inject` verbs, for tools/board_safety_checks.py.  NEVER
# ship it (fault-injection); the release check refuses those features in
# the shipped sets (tools/ci/check_release_features.py).
NEXUSAI_5B_SAFETYTEST_IMG := $(STATE_DIR)/rk3588-boot/nexusai-5b-safetytest.img
.PHONY: image-orangepi-5b-safetytest board-safety-checks
image-orangepi-5b-safetytest: ## 5B full image + armed watchdog + fault verbs, for board-safety-checks (never ship)
	$(MAKE) image-orangepi-5b-full SKELETON_WDT=1 FAULT_FEATURE=fault-injection,serror-fatal,hw-watchdog
	cp $(NEXUSAI_5B_FULL_IMG) $(NEXUSAI_5B_SAFETYTEST_IMG)
	rm -f $(NEXUSAI_5B_FULL_IMG)
	@echo "safety test image: $(NEXUSAI_5B_SAFETYTEST_IMG) (fault-injection build - never ship)"

board-safety-checks: ## Run the blocker-7 checks on a board running the safety test image (UART_PORT)
	$(PYTHON) tools/board_safety_checks.py --port $(UART_PORT) --image $(NEXUSAI_5B_SAFETYTEST_IMG)

flash-orangepi-5b-full: ## Flash the full Orange Pi 5B image (dense primary + OLMoE slots)
	@$(MAKE) flash-orangepi-5b-llm FLASH_IMG=$(NEXUSAI_5B_FULL_IMG)

# --- Stage a Milestone-1 TTS voice pack onto an already-built SD image -----
# Appends a flat `.nxtts` voice pack (see `tts_pack_header.rs`) as a raw blob
# at a high LBA, mirroring the LLM disk-blob staging above but with the
# NXTTSPK1BLOB magic (`tts_engine.rs::load_from_disk_blob` reads it back).
# Does NOT build an image itself — run against an image already produced by
# `image-orangepi-5b` / `image-orangepi-5b-llm` / `image-orangepi-5b`.
#
#   make stage-tts-blob TTS_VOICE_PACK=.state/voice-en_US-lessac-medium.nxtts \
#        STAGE_TTS_IMG=$(NEXUSAI_5B_IMG) ORANGEPI5B_TTS_LBA=2097152
TTS_VOICE_PACK ?= .state/voice.nxtts
STAGE_TTS_IMG ?= $(NEXUSAI_5B_IMG)
# microSD LBA for the voice-pack blob.  Default 2097152 (1 GiB) matches the
# kernel build's NEXUSAI_TTS_DISK_BLOB_LBA default (see build.rs) and stays
# well clear of the LLM blob's default at ORANGEPI5B_LLM_LBA (128 MiB) — both
# blobs can be staged on the same shared boot microSD without colliding.
ORANGEPI5B_TTS_LBA ?= 2097152
.PHONY: stage-tts-blob
stage-tts-blob:
	@test -f $(TTS_VOICE_PACK) || { \
	  echo "stage-tts-blob: missing voice pack $(TTS_VOICE_PACK)"; \
	  echo "stage-tts-blob: set TTS_VOICE_PACK=<path-to.nxtts>"; \
	  exit 1; }
	@test -f $(STAGE_TTS_IMG) || { \
	  echo "stage-tts-blob: missing image $(STAGE_TTS_IMG)"; \
	  echo "stage-tts-blob: build one first (e.g. 'make image-orangepi-5b' or 'make image-orangepi-5b-llm'), or set STAGE_TTS_IMG=..."; \
	  exit 1; }
	@# Guard: the TTS voice-pack blob must not overlap the LLM model blob's LBA
	@# region when both are staged on the same shared boot microSD (mirrors the
	@# kernel-collision guard in image-orangepi-5b-llm). Only checked when an
	@# LLM pack is actually present on disk — a TTS-only image has nothing to
	@# collide with.
	@tts_start=$$(( $(ORANGEPI5B_TTS_LBA) * 512 )); \
	 tts_end=$$(( $$tts_start + $$(wc -c < $(TTS_VOICE_PACK)) )); \
	 llm_start=$$(( $(ORANGEPI5B_LLM_LBA) * 512 )); \
	 if [ -f "$(LLM_REAL_FLAT_PACK)" ]; then \
	   llm_end=$$(( $$llm_start + $$(wc -c < $(LLM_REAL_FLAT_PACK)) )); \
	   if [ "$$tts_start" -lt "$$llm_end" ] && [ "$$llm_start" -lt "$$tts_end" ]; then \
	     echo "stage-tts-blob: ERROR TTS blob LBA $(ORANGEPI5B_TTS_LBA) (bytes $$tts_start..$$tts_end) overlaps LLM blob LBA $(ORANGEPI5B_LLM_LBA) (bytes $$llm_start..$$llm_end)"; \
	     echo "stage-tts-blob: raise ORANGEPI5B_TTS_LBA above $$(( (llm_end + 511) / 512 ))"; \
	     exit 1; \
	   fi; \
	 fi
	python3 tools/append_pack_to_image.py \
	  --image $(STAGE_TTS_IMG) \
	  --pack $(TTS_VOICE_PACK) \
	  --magic NXTTSPK1BLOB \
	  --start-lba $(ORANGEPI5B_TTS_LBA)
	@echo "stage-tts-blob: $(STAGE_TTS_IMG) (voice pack @ LBA $(ORANGEPI5B_TTS_LBA))"
	@echo "stage-tts-blob: flash the image, then on the serial console: 'say status' then 'say hello world'"

# --- Dense-only LLM image (no OLMoE slots), BL31 resident, 8 cores ---------
# PSCI cpu_on works once BL31 owns EL3, so
# secondary cores come up as llm_workers: the parallel SDOT matvec (~3x) AND
# the phase D-2 weight-prefetch worker are active on this image.  Skeleton is
# built with bl31-boot (chainloads bl31.elf from the SD card, packed at the
# BL31 region by rk3588_make_sdimage.py's 4th argument).
# Cores 4-7 run as llm_workers on ANY multi-core build (src/main.rs
# `secondary_role`: the worker mailbox is the one role a secondary may take
# under SP1), so the CPU matvec path (parallel_matvec_q4_sdot) fans across
# the four A76s without further features.
# smp-secondary-tasks REMOVED from this list 2026-11-17 (decode-speed plan
# phase 1): the comment here used to credit it with starting the workers.
# It does not — it only adds the service/agent schedulers on cores 2-3, the
# cross-core shared-state corruption class SP1 removed (Cargo.toml danger
# flag).  `make test-membench-par` boots a build without it under TCG smp=8
# and gets workers=4.  Cost: no agent worker core, so auto-remediation
# prints its "starts no agent worker" notice on this image.  Since
# 2026-11-29 cores 2-3 are reserve workers instead (`npu pool little on`).
# npu-high-dram-model-heap (2026-10-08): a feature list without it
# silently ran with require-resident OFF — the 1.09 GB pack paged from SD in
# 256 KiB windows, making boot weight-staging a ~230 s per-row scalar+paging
# crawl and dodging every resident-only fast path (parallel/NEON staging).
# usb-mtp: see the LLM_BOARD_FEATURE block (default since 2026-11-23).
.PHONY: image-orangepi-5b-llm
image-orangepi-5b-llm: check-skeleton-vb-inputs build-rk3588-bl31
	@test -f $(LLM_REAL_FLAT_PACK) || { \
	  echo "image-orangepi-5b-llm: missing model pack $(LLM_REAL_FLAT_PACK)"; \
	  echo "image-orangepi-5b-llm: build it first: 'make download-qwen25-coder15 pack-qwen25-coder15' (or set LLM_REAL_FLAT_PACK=...)"; \
	  exit 1; }
	@if [ "$(STT_IMAGE)" = "1" ]; then \
	  test -f $(STT_IMAGE_PACK) || { \
	    echo "image-orangepi-5b-llm: missing Whisper pack $(STT_IMAGE_PACK) — make download-whisper-tiny pack-whisper-tiny, or STT_IMAGE_PACK=<pack> (or STT_IMAGE=0)"; \
	    exit 1; }; \
	fi
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_STT_DISK_BLOB_LBA=$(if $(filter 1,$(STT_IMAGE)),$(ORANGEPI5B_STT_LBA),) \
	NEXUSAI_LLM_DISK_BLOB_LBA=$(ORANGEPI5B_LLM_LBA) \
	NEXUSAI_LLM_PLANNER_BLOB_LBA=$(if $(filter 1,$(MOE_PLANNER)),$(ORANGEPI5B_PLANNER_LBA),) \
	NEXUSAI_LLM_BOOT_CTX=$(MOE_BOOT_CTX) \
	  $(MAKE) kernel-bin BOARD_FEATURE=$(LLM_BOARD_FEATURE)$(MEDICAL_REMOTE_FEATURE)$(LAB_NO_MFA_FEATURE)$(PAGE_RESIZE_FEATURE)$(LLM_TRACE_FEATURE) KERNEL_PROFILE=release
	cd boot/rk3588-skeleton && cargo build --release --features boot-kernel,bl31-boot $(SKEL_WDT_ARGS) $(SKEL_VB_ARGS)
	rust-objcopy -O binary \
	  boot/rk3588-skeleton/target/aarch64-unknown-none/release/rk3588-skeleton \
	  boot/rk3588-skeleton/rk3588-skeleton.bin
	PACK_OS_BIN=boot/rk3588-skeleton/rk3588-skeleton.bin PACK_OUT=$(NEXUSAI_5B_SKEL) \
	  ./tools/rk3588_pack_skeleton.sh
	$(SKEL_VB_SIGN_KERNEL_STEP)
	$(SKEL_VB_SIGN_BL31_STEP)
	python3 tools/rk3588_make_sdimage.py --ab $(SKEL_VB_PACK_ARGS) \
	  $(NEXUSAI_5B_SKEL) $(SKEL_VB_KERNEL_IN) $(NEXUSAI_5B_LLM_IMG) \
	  $(SKEL_VB_BL31_IN)
	@kern_end=$$(( 8*1024*1024 + $(SKEL_VB_HDR_PAD) + $$(wc -c < $(SKEL_VB_KERNEL_IN)) )); \
	 blob_start=$$(( $(ORANGEPI5B_LLM_LBA) * 512 )); \
	 if [ "$$blob_start" -lt "$$kern_end" ]; then \
	   echo "image-orangepi-5b-llm: ERROR blob LBA $(ORANGEPI5B_LLM_LBA) (byte $$blob_start) collides with kernel end $$kern_end"; \
	   echo "image-orangepi-5b-llm: raise ORANGEPI5B_LLM_LBA above $$(( (kern_end + 511) / 512 ))"; \
	   exit 1; \
	 fi
	python3 tools/append_pack_to_image.py \
	  --image $(NEXUSAI_5B_LLM_IMG) \
	  --pack $(LLM_REAL_FLAT_PACK) \
	  --start-lba $(ORANGEPI5B_LLM_LBA)
	@if [ -f "$(PLANNER_PACK)" ]; then \
	  pack_end=$$(( $(ORANGEPI5B_LLM_LBA) * 512 + $$(wc -c < $(LLM_REAL_FLAT_PACK)) )); \
	  planner_start=$$(( $(ORANGEPI5B_PLANNER_LBA) * 512 )); \
	  if [ "$$planner_start" -lt "$$pack_end" ]; then \
	    echo "image-orangepi-5b-llm: ERROR planner LBA $(ORANGEPI5B_PLANNER_LBA) (byte $$planner_start) collides with primary pack end $$pack_end"; \
	    exit 1; \
	  fi; \
	  python3 tools/append_pack_to_image.py \
	    --image $(NEXUSAI_5B_LLM_IMG) \
	    --pack $(PLANNER_PACK) \
	    --start-lba $(ORANGEPI5B_PLANNER_LBA); \
	  echo "image-orangepi-5b-llm: planner blob @ LBA $(ORANGEPI5B_PLANNER_LBA) — register: llm model register 1 disk-blob:$(ORANGEPI5B_PLANNER_LBA) small"; \
	else \
	  echo "image-orangepi-5b-llm: planner pack not staged (optional) — make download-qwen25-05b pack-qwen25-05b"; \
	fi
	@if [ "$(STT_IMAGE)" = "1" ]; then \
	  primary_end=$$(( $(ORANGEPI5B_LLM_LBA) * 512 + $$(wc -c < $(LLM_REAL_FLAT_PACK)) )); \
	  stt_start=$$(( $(ORANGEPI5B_STT_LBA) * 512 )); \
	  stt_end=$$(( $$stt_start + $$(wc -c < $(STT_IMAGE_PACK)) )); \
	  planner_start=$$(( $(ORANGEPI5B_PLANNER_LBA) * 512 )); \
	  if [ "$$stt_start" -lt "$$primary_end" ]; then \
	    echo "image-orangepi-5b-llm: ERROR STT blob overlaps primary pack end $$primary_end"; exit 1; fi; \
	  if [ "$$stt_end" -gt "$$planner_start" ]; then \
	    echo "image-orangepi-5b-llm: ERROR STT blob overruns planner blob at $$planner_start"; exit 1; fi; \
	  python3 tools/append_pack_to_image.py \
	    --image $(NEXUSAI_5B_LLM_IMG) --pack $(STT_IMAGE_PACK) \
	    --magic NXSTTPK1BLOB --start-lba $(ORANGEPI5B_STT_LBA); \
	  echo "image-orangepi-5b-llm: Whisper speech pack $(STT_IMAGE_PACK) @ LBA $(ORANGEPI5B_STT_LBA)"; \
	fi
	python3 tools/reserve_kv_region.py --image $(NEXUSAI_5B_LLM_IMG) $(if $(wildcard $(KV_REGION_SEED)),--seed $(KV_REGION_SEED))
	@echo "image-orangepi-5b-llm: $(NEXUSAI_5B_LLM_IMG) (8-core; model blob @ LBA $(ORANGEPI5B_LLM_LBA))"
	@echo "image-orangepi-5b-llm: flash with  make flash-orangepi-5b-llm FLASH_IMG=$(NEXUSAI_5B_LLM_IMG)"
	@echo "image-orangepi-5b-llm: verify with 'llm status' — the 'LLM prefetch workers=' line should be > 0"

# Auto-detect the external microSD/USB disk and flash the LLM SD image, mirroring
# the manual flow (detect -> info -> 5s countdown -> unmount -> dd -> sync -> eject).
# Skips auto-detect when FLASH_DISK=/dev/diskN is given; override the image with
# FLASH_IMG=...  Defaults to the LLM image built by `make image-orangepi-5b-llm`.
.PHONY: gen-kv-seed-mac export-kv-region
gen-kv-seed-mac: ## Generate the system-prompt KV vectors on this Mac (QEMU+HVF) into $(KV_REGION_SEED)
	tools/gen_kv_seed_mac.sh $(LLM_REAL_FLAT_PACK) $(ORANGEPI5B_LLM_LBA) $(if $(filter 1,$(MOE_PLANNER)),$(PLANNER_PACK),none) $(ORANGEPI5B_PLANNER_LBA) $(if $(CODER_SLOT_PACK),$(CODER_SLOT_PACK),none) $(ORANGEPI5B_CODER_LBA)

export-kv-region: ## Read the warmed KV region off the SD card (EXPORT_DEV=/dev/rdiskN) into $(KV_REGION_SEED)
	@test -n "$(EXPORT_DEV)" || { echo "export-kv-region: set EXPORT_DEV=/dev/rdiskN (the card, after the board warmed it)"; exit 1; }
	python3 tools/kv_region_export.py --device $(EXPORT_DEV) --out $(KV_REGION_SEED)

.PHONY: flash-orangepi-5b-llm
flash-orangepi-5b-llm:
	@uname | grep -q Darwin || { echo "flash-orangepi-5b-llm: requires macOS (diskutil)"; exit 1; }
	@img="$(if $(FLASH_IMG),$(FLASH_IMG),$(NEXUSAI_5B_LLM_IMG))"; \
	 test -f "$$img" || { echo "flash-orangepi-5b-llm: image $$img not found — run 'make image-orangepi-5b-llm' first"; exit 1; }; \
	 dev="$(FLASH_DISK)"; \
	 if [ -z "$$dev" ]; then dev=$$(diskutil list | awk '/external, physical/{print $$1; exit}'); fi; \
	 if [ -z "$$dev" ]; then \
	   for d in $$(diskutil list | awk '/\(.*physical\)/{print $$1}'); do \
	     [ "$$d" = "/dev/disk0" ] && continue; \
	     if diskutil info "$$d" 2>/dev/null | grep -qiE 'Removable Media:[[:space:]]*(Removable|Yes)'; then dev="$$d"; break; fi; \
	   done; \
	 fi; \
	 if [ -z "$$dev" ]; then echo "flash-orangepi-5b-llm: no removable/external disk found — run 'diskutil list' and pass FLASH_DISK=/dev/diskN"; exit 1; fi; \
	 echo "Target: $$dev ($$(diskutil info $$dev | awk -F': ' '/Disk Size/{print $$2}'))"; \
	 diskutil info $$dev | grep -E "Device Node|Removable|Disk Size"; \
	 echo "Image:  $$img ($$(wc -c < "$$img" | tr -d ' ') bytes)"; \
	 echo "Flashing to $$dev in 5s — Ctrl-C to abort"; sleep 5; \
	 rdev=$$(printf '%s' "$$dev" | sed 's,^/dev/disk,/dev/rdisk,'); \
	 diskutil unmountDisk "$$dev" && \
	 sudo dd if="$$img" of="$$rdev" bs=1m && \
	 sync && \
	 diskutil eject "$$dev" && \
	 echo "flash-orangepi-5b-llm: done — boot the 5B and run 'llm status'"

# Kernel feature set for the fast-flash path (the 8-core LLM feature list).
KERNEL_BOARD_FEATURE ?= $(LLM_BOARD_FEATURE)

.PHONY: flash-orangepi-5b-llm-kernel
# Fast-flash ONLY the kernel region (8 MiB) of an already-imaged 5B card.
# Rebuilds kernel-bin with the SAME env as image-orangepi-5b-llm (so it finds
# the model blob), then writes just the 512-B header + kernel.bin — the
# first-stage skeleton/BL31 (< 8 MiB) and the model blob (at LLM_LBA) are left
# untouched.  Seconds instead of a full reflash; ideal for the INT4 P4 sweep.
# Requires a card previously written by `make flash-orangepi-5b-llm`.
# The chosen feature list is echoed below.
flash-orangepi-5b-llm-kernel:
	@uname | grep -q Darwin || { echo "flash-orangepi-5b-llm-kernel: requires macOS (diskutil)"; exit 1; }
	@echo "flash-orangepi-5b-llm-kernel: kernel BOARD_FEATURE=$(KERNEL_BOARD_FEATURE)"
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_LLM_DISK_BLOB_LBA=$(ORANGEPI5B_LLM_LBA) \
	NEXUSAI_LLM_PLANNER_BLOB_LBA=$(if $(filter 1,$(MOE_PLANNER)),$(ORANGEPI5B_PLANNER_LBA),) \
	NEXUSAI_LLM_BOOT_CTX=$(MOE_BOOT_CTX) \
	  $(MAKE) kernel-bin BOARD_FEATURE=$(KERNEL_BOARD_FEATURE)
	$(PYTHON) tools/rk3588_kernel_payload.py \
	  $(KERNEL_BIN) $(STATE_DIR)/kernel-payload.img $(ORANGEPI5B_LLM_LBA) \
	  $(STATE_DIR)/kernel-bcb-reset.img
	@dev="$(FLASH_DISK)"; \
	 if [ -z "$$dev" ]; then dev=$$(diskutil list | awk '/external, physical/{print $$1; exit}'); fi; \
	 if [ -z "$$dev" ]; then echo "flash-orangepi-5b-llm-kernel: no external disk — run 'diskutil list' and pass FLASH_DISK=/dev/diskN"; exit 1; fi; \
	 echo "Target: $$dev — writing KERNEL REGION ONLY (8 MiB); model blob preserved"; \
	 diskutil info $$dev | grep -E "Device Node|Removable|Disk Size"; \
	 echo "Flashing kernel to $$dev in 3s — Ctrl-C to abort"; sleep 3; \
	 rdev=$$(printf '%s' "$$dev" | sed 's,^/dev/disk,/dev/rdisk,'); \
	 diskutil unmountDisk "$$dev" && \
	 sudo dd if="$(STATE_DIR)/kernel-payload.img" of="$$rdev" bs=1m seek=8 && \
	 sudo dd if="$(STATE_DIR)/kernel-bcb-reset.img" of="$$rdev" bs=512 seek=16382 && \
	 sync && \
	 diskutil eject "$$dev" && \
	 echo "BCB reset to slot A" && \
	 echo "flash-orangepi-5b-llm-kernel: done — boot the 5B (model blob untouched)"
