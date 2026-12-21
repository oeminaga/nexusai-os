#!/usr/bin/env bash
#
# scripts/flash.sh — operator-friendly end-to-end flasher.
#
# Wraps the per-device provisioning, image build, and `tools/flash_device.py`
# into a single command.  Two modes:
#
#   * Interactive (no flags or only --board): prompts at each step.
#   * Non-interactive: every required argument supplied; suitable for
#     fleet shell loops and CI.
#
# Examples:
#
#   # Interactive: pick the board, the device, and the serial as you go.
#   scripts/flash.sh
#
#   # Production flash for one device (full identity bundle):
#   scripts/flash.sh \
#       --board raspberry-pi \
#       --device /dev/disk4 \
#       --serial DEV-0001 \
#       --hostname dev0001.example.com \
#       --ca-cert manufacturing/ca.crt \
#       --ca-key  manufacturing/ca.key
#
#   # Dev / bench (no per-device identity, no production gates):
#   scripts/flash.sh --board raspberry-pi --device /dev/disk4 --dev
#
#   # Resume after a failed flash (image already built, just retry write):
#   scripts/flash.sh \
#       --board raspberry-pi --device /dev/disk4 --serial DEV-0001 --skip-provision --skip-image
#
# Exit codes:
#   0  flash completed (verify passed, identity injected if --serial)
#   1  flash failed (build, write, verify, or inject error)
#   2  invalid invocation / safety refusal / prerequisite missing
#
# Frameworks: HIPAA §164.312(a)(2)(iv), NIST SP 800-88 (media handling),
#             IEC 62443-4-1 SR-7 (component installation).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(dirname "$SCRIPT_DIR")"

cd "$REPO_ROOT"

# ── colours ──────────────────────────────────────────────────────────────────
# Use ANSI when stderr is a tty; degrade to plain text in pipelines.
if [[ -t 2 ]]; then
    BOLD=$'\033[1m'
    DIM=$'\033[2m'
    RED=$'\033[31m'
    GREEN=$'\033[32m'
    YELLOW=$'\033[33m'
    BLUE=$'\033[34m'
    RESET=$'\033[0m'
else
    BOLD=""
    DIM=""
    RED=""
    GREEN=""
    YELLOW=""
    BLUE=""
    RESET=""
fi

step() { printf "%s==>%s %s%s%s\n" "$BLUE" "$RESET" "$BOLD" "$*" "$RESET"; }
ok()   { printf "%s ok%s  %s\n" "$GREEN" "$RESET" "$*"; }
warn() { printf "%swarn%s %s\n" "$YELLOW" "$RESET" "$*" >&2; }
die()  { printf "%sfail%s %s\n" "$RED" "$RESET" "$1" >&2; exit "${2:-1}"; }

# ── usage ────────────────────────────────────────────────────────────────────

usage() {
    cat <<'EOF'
flash.sh — end-to-end NexusAI OS flasher

Usage: scripts/flash.sh [options]

Required:
  --board <name>           Target board.  One of:
                             raspberry-pi
                             orangepi-ai-station
                             orangepi-5-ultra
                             orangepi-5-plus    (dual boot: vendor SPL in
                                                 SPI loads our FIT from the
                                                 SD; the 5B's models; --dev only)
                             arduino-ventuno-q
                             ti-am62x
                             orangepi-5b        (skeleton -> BL31 -> kernel;
                                                 --dev only)
  --no-models              orangepi-5b and orangepi-5-plus.  Build and flash
                           the small kernel-only image (no model packs) for
                           driver and board work.  Without it the full image
                           is used: 8-core kernel, the primary model, the
                           OLMoE slots and the baked prompt seed (the 5 Plus
                           card carries the 5B's layout, 2026-12-17).
  --device <path>          Block device to flash (e.g. /dev/disk4).
                           If omitted, the SD card is detected before anything
                           is built: one is selected (the final prompt still
                           shows it); none or several list the disks and ask.

Production identity (use ALL or NONE):
  --serial <id>            Per-device serial.  Triggers `make provision`
                           and post-flash identity injection.
                           Format: [A-Za-z0-9_-]{1,64}
  --hostname <fqdn>        FQDN to embed in the TLS cert SAN.
  --ca-cert <path>         Manufacturer CA certificate (PEM).
  --ca-key  <path>         Manufacturer CA private key (PEM).

Or:
  --dev                    Skip identity injection (bench / staging only).

KV seed (orangepi-5b llm / bl31-llm only):
  --kv-seed <mode>         How the baked system-prompt KV vectors are handled:
                             auto   regenerate (make gen-kv-seed-mac, ~25 min)
                                    only when the seed is missing or stale (default)
                             regen  always regenerate before building
                             stale  ship whatever seed exists, even if stale
                             off    no check; the image build refuses a stale seed

Flow control:
  --skip-provision         Reuse an existing provisioning/<serial>/ bundle.
  --skip-image             Reuse an existing image (don't rebuild).
  --skip-confirm           Skip the final "yes/no" prompt.  Required for
                           non-interactive (CI) invocation.
  --allow-large            Permit > 1 TiB targets (refuses by default).
  --wipe-fs-volume         DESTROY the card's data volume (recordings, users,
                           audit chain) after the image; flash_device.py asks
                           for a typed WIPE.  Default: the volume is kept.
  --keep-mounted           Don't eject the card after flash (saves time
                           when flashing in a batch).
  --keep-image             Keep the built image after a successful flash
                           (also KEEP_IMAGE=1).  Default: it is deleted -
                           the card has it, a 5B image is about 13 GiB and
                           the next flash builds a new one anyway.

Misc:
  --image-size <SIZE>      Disk-image size to allocate (e.g. 4G, 8G).
                           Defaults to whatever the Makefile target
                           computes for the board.
  --quiet                  Less chatter.
  -h, --help               Show this help.

Exit codes:
  0  done
  1  flash failed
  2  invalid invocation / safety refusal
EOF
}

# ── arg parsing ──────────────────────────────────────────────────────────────

BOARD=""
DEVICE=""
SERIAL=""
HOSTNAME_ARG=""
CA_CERT=""
CA_KEY=""
DEV_MODE=0
SKIP_PROVISION=0
SKIP_IMAGE=0
SKIP_CONFIRM=0
ALLOW_LARGE=0
WIPE_FS_VOLUME=0   # final review I-3 (2026-11-27): the data volume is kept unless asked
KEEP_MOUNTED=0
# 2026-12-13: the disk filled up with images nobody would flash again.
KEEP_IMAGE="${KEEP_IMAGE:-0}"
IMAGE_SIZE=""
QUIET=0
# orangepi-5b has ONE image (2026-11-29, owner decision: no more variants).  The
# six variants differed by "models or not", "1 core or 8" and "MoE or not"; the
# 8-core dense+MoE card is a superset of the four model-carrying ones.  MODELS=0
# (--no-models) is the kernel-only image kept as a tool: a driver edit-flash-boot
# round should not rewrite 14 GiB of model packs.
MODELS=1
KV_SEED="auto"       # orangepi-5b full image: auto | regen | stale | off

# ── saved operator defaults (2026-11-01) ─────────────────────────────────────
# `make flash-config BOARD=… DEVICE=… [MODELS=0]` writes .state/flash.conf (untracked,
# per-workstation) so a bench loop is just `make flash`.  Parsed as strict
# key=value lines, never sourced.  Command-line flags override every key.  The
# final yes/no prompt cannot be configured away (no skip_confirm key): a saved
# device path can name a different disk after a replug, so the operator always
# sees what is about to be overwritten.  flash_device.py still refuses internal
# and system disks.
FLASH_CONFIG_FILE="${FLASH_CONFIG:-.state/flash.conf}"
DEVICE_FROM_CONFIG=0
if [[ -f "$FLASH_CONFIG_FILE" ]]; then
    while IFS= read -r line || [[ -n "$line" ]]; do
        line="${line%%#*}"
        line="${line//[[:space:]]/}"
        [[ -z "$line" ]] && continue
        [[ "$line" == *=* ]] || die "$FLASH_CONFIG_FILE: expected key=value, got '$line'" 2
        key="${line%%=*}"; val="${line#*=}"
        case "$key" in
            board)        BOARD="$val";;
            models)       [[ "$val" == 0 ]] && MODELS=0;;
            # Removed 2026-11-29.  A saved variant= must not break `make flash`
            # on a bench that configured one; every old value now means the one
            # full image, except the two that carried no model.
            variant)      case "$val" in
                              bl31|plain) MODELS=0;;
                          esac
                          warn "$FLASH_CONFIG_FILE: variant=$val is obsolete (one image now); re-run 'make flash-config'";;
            device)       DEVICE="$val"; DEVICE_FROM_CONFIG=1;;
            dev)          [[ "$val" == 1 ]] && DEV_MODE=1;;
            keep_mounted) [[ "$val" == 1 ]] && KEEP_MOUNTED=1;;
            kv_seed)      KV_SEED="$val";;
            # Per-card file-system key (2026-12-21): the image bakes no seed,
            # each card makes its own at first boot.  Read by the Makefile.
            device_seed)  [[ "$val" == 1 ]] && export DEVICE_SEED=1;;
            # Older spelling of kv_seed=stale.
            kv_seed_allow_stale) [[ "$val" == 1 ]] && KV_SEED=stale;;
            *) die "$FLASH_CONFIG_FILE: unknown key '$key' (board models device dev keep_mounted kv_seed device_seed)" 2;;
        esac
    done < "$FLASH_CONFIG_FILE"
fi

while [[ $# -gt 0 ]]; do
    case "$1" in
        --board)         BOARD="$2"; shift 2;;
        --device)        DEVICE="$2"; DEVICE_FROM_CONFIG=0; shift 2;;
        --serial)        SERIAL="$2"; shift 2;;
        --hostname)      HOSTNAME_ARG="$2"; shift 2;;
        --ca-cert)       CA_CERT="$2"; shift 2;;
        --ca-key)        CA_KEY="$2"; shift 2;;
        --dev)           DEV_MODE=1; shift;;
        --skip-provision) SKIP_PROVISION=1; shift;;
        --skip-image)    SKIP_IMAGE=1; shift;;
        --skip-confirm)  SKIP_CONFIRM=1; shift;;
        --allow-large)   ALLOW_LARGE=1; shift;;
        --wipe-fs-volume) WIPE_FS_VOLUME=1; shift;;
        --keep-mounted)  KEEP_MOUNTED=1; shift;;
        --keep-image)    KEEP_IMAGE=1; shift;;
        --image-size)    IMAGE_SIZE="$2"; shift 2;;
        --no-models)     MODELS=0; shift;;
        --variant)       die "--variant was removed (2026-11-29): orangepi-5b has one image; use --no-models for the kernel-only image" 2;;
        --kv-seed)       KV_SEED="$2"; shift 2;;
        --quiet)         QUIET=1; shift;;
        -h|--help)       usage; exit 0;;
        *) die "unknown option: $1.  Run 'flash.sh --help' for usage." 2;;
    esac
done

# ── prerequisite checks ──────────────────────────────────────────────────────

step "Checking prerequisites"
need() { command -v "$1" >/dev/null 2>&1 || die "missing tool: $1.  Install it before re-running." 2; }
need python3
need make
need bash
need dd
# `cargo` is needed for the image build; let make discover the user's PATH.
if ! command -v cargo >/dev/null 2>&1; then
    if [[ -x "$HOME/.cargo/bin/cargo" ]]; then
        export PATH="$HOME/.cargo/bin:$PATH"
    else
        die "missing tool: cargo (Rust toolchain).  Install via rustup." 2
    fi
fi
[[ "$QUIET" -eq 0 ]] && ok "tools present"
if [[ -f "$FLASH_CONFIG_FILE" ]]; then step "Defaults from $FLASH_CONFIG_FILE (flags override)"; fi

# ── board validation ─────────────────────────────────────────────────────────

VALID_BOARDS=(raspberry-pi orangepi-ai-station orangepi-5-ultra orangepi-5-plus arduino-ventuno-q ti-am62x orangepi-5b)

# The Orange Pi 5B does not boot the U-Boot/FAT `disk.img` the other boards use.
# It boots boot/rk3588-skeleton -> BL31 -> kernel from a raw RKNS image under
# .state/rk3588-boot/.  There are two images, both BL31-resident and 8-core
# (2026-11-29: single-core board images were removed):
#
#   full      primary model + OLMoE slots + baked prompt seed   (default)
#   nomodels  kernel only (MODELS=0), for driver and board work
#
# Because the image has no mountable FAT boot partition, post-flash identity
# injection (`--serial`) cannot work here — see the PROD_MODE guard below.
is_5b() { [[ "$BOARD" == "orangepi-5b" ]]; }

# The Orange Pi 5 Plus (2026-12-17) boots like a dual-boot machine: Orange
# Pi's SPL + U-Boot stay in the SPI flash (Ubuntu on the eMMC is what boots
# with no card), and that SPL tries the SD card first, where this image puts
# a FIT of our TF-A BL31 + the kernel + the 5 Plus DTB
# (tools/boot/make_opi5plus_fit_image.sh).  It is the only 5 Plus path that
# has run on the board; the older U-Boot/FAT `image-orangepi-5-plus` disk.img
# is still built by its own make target.  Raw image, no FAT partition (no
# --serial).  It shares .state/rk3588-boot/ with the 5B images.  Since
# 2026-12-17 it has the same two images as the 5B: full (the 5B's model
# layout, image-orangepi-5-plus-full) and kernel only (MODELS=0, the FIT).
is_5plus() { [[ "$BOARD" == "orangepi-5-plus" ]]; }
is_raw_rk() { is_5b || is_5plus; }

resolve_5b_image() {
    if [[ "$MODELS" -eq 1 ]]; then
        IMAGE_TARGET="image-orangepi-5b-full"
        IMAGE_PATH_5B=".state/rk3588-boot/nexusai-5b-full.img"
    else
        IMAGE_TARGET="image-orangepi-5b-nomodels"
        IMAGE_PATH_5B=".state/rk3588-boot/nexusai-5b.img"
    fi
}

prompt_board() {
    printf "\nSelect target board:\n"
    local i=1
    for b in "${VALID_BOARDS[@]}"; do
        printf "  %d) %s\n" "$i" "$b"
        i=$((i + 1))
    done
    printf "Choice [1-%d]: " "${#VALID_BOARDS[@]}"
    read -r choice
    if ! [[ "$choice" =~ ^[0-9]+$ ]] || (( choice < 1 || choice > ${#VALID_BOARDS[@]} )); then
        die "invalid choice: $choice" 2
    fi
    BOARD="${VALID_BOARDS[$((choice - 1))]}"
}

if [[ -z "$BOARD" ]]; then
    prompt_board
fi
valid=0
for b in "${VALID_BOARDS[@]}"; do
    [[ "$b" == "$BOARD" ]] && valid=1
done
[[ "$valid" -eq 1 ]] || die "unknown board: $BOARD.  Run 'flash.sh --help' for the list." 2

step "Board: $BOARD"

# ── identity-mode validation ─────────────────────────────────────────────────

PROD_MODE=0
if [[ -n "$SERIAL" ]] && is_raw_rk; then
    # Identity injection mounts the FAT boot partition after dd; the 5B RKNS
    # image is raw (skeleton/BL31/kernel at fixed LBAs, no partition table), so
    # there is nothing to mount.  Fail loudly rather than flash a card the
    # operator believes carries an identity but does not.
    die "$BOARD has no FAT boot partition — --serial identity injection is not supported.
     Flash with --dev, then provision over the console/network." 2
fi
if [[ -n "$SERIAL" ]]; then
    PROD_MODE=1
    if [[ "$DEV_MODE" -eq 1 ]]; then
        die "--serial and --dev are mutually exclusive (production vs bench)." 2
    fi
    # Serial format check FIRST — path-traversal protection should
    # fire before any file-existence probe so a malicious value can't
    # influence later messages.  Matches provision_device.py.
    [[ "$SERIAL" =~ ^[A-Za-z0-9_-]{1,64}$ ]] \
        || die "serial fails [A-Za-z0-9_-]{1,64} check: '$SERIAL'" 2
    if [[ "$SKIP_PROVISION" -eq 0 ]]; then
        # Validate that we have everything provisioning needs.
        [[ -n "$HOSTNAME_ARG" ]] || die "--serial supplied but --hostname missing.  Pass --hostname <fqdn>." 2
        [[ -n "$CA_CERT" ]] || die "--serial supplied but --ca-cert missing.  Pass --ca-cert <path>." 2
        [[ -n "$CA_KEY"  ]] || die "--serial supplied but --ca-key missing.  Pass --ca-key <path>."  2
        [[ -f "$CA_CERT" ]] || die "ca-cert not found: $CA_CERT" 2
        [[ -f "$CA_KEY"  ]] || die "ca-key not found: $CA_KEY" 2
    fi
elif [[ "$DEV_MODE" -eq 0 ]]; then
    warn "Neither --serial nor --dev given.  Defaulting to --dev (bench mode)."
    warn "Pass --serial DEV-… (with --hostname / --ca-cert / --ca-key) for production."
    DEV_MODE=1
fi

if [[ "$PROD_MODE" -eq 1 ]]; then
    step "Mode: production (serial=$SERIAL)"
else
    step "Mode: dev (no per-device identity)"
fi

# ── step 0: SD drive preflight ───────────────────────────────────────────────
# 2026-11-02: the device used to be looked at only after the image build, so a
# forgotten card cost the whole build (plus a ~25 min KV seed regen when stale).
# Check first, before provisioning leaves a bundle a re-run would refuse.
flash_check() {
    if [[ "$ALLOW_LARGE" -eq 1 ]]; then
        python3 tools/flash_device.py check --allow-large "$@"
    else
        python3 tools/flash_device.py check "$@"
    fi
}

# A saved path going stale is routine (macOS renumbers disks on replug), so
# look for the card instead.  2026-11-05: existence is not enough — a mounted
# disk image can take over the old node (disk28 came back as a "Disk Image"
# protocol device while the real card landed on disk29), so validate the saved
# path with flash_device.py check and fall back to detection when it rejects
# the device.  A path given as a flag is never substituted.
if [[ -n "$DEVICE" && "$DEVICE_FROM_CONFIG" -eq 1 ]]; then
    if [[ ! -e "$DEVICE" ]]; then
        warn "saved device $DEVICE is not present; looking for an SD card instead."
        DEVICE=""
        DEVICE_FROM_CONFIG=0
    elif ! flash_check --device "$DEVICE" >/dev/null 2>&1; then
        warn "saved device $DEVICE is not a flashable SD card (node was taken over); looking for one instead."
        DEVICE=""
        DEVICE_FROM_CONFIG=0
    fi
fi

DEVICE_INFO=""
if [[ -z "$DEVICE" ]]; then
    # Nobody would see which disk detection chose.
    [[ "$SKIP_CONFIRM" -eq 0 ]] \
        || die "--skip-confirm needs a named disk; pass --device (make flash DEVICE=/dev/diskN)." 2
    step "Looking for an SD card"
    cards=$(flash_check) || die "could not enumerate block devices." 1
    if [[ -z "$cards" ]]; then
        # A reader that misreports its media lands here too, so offer the
        # listing rather than a dead end.  The answer still has to pass the
        # flash_check below, and the final prompt still shows the disk.
        python3 tools/flash_device.py list
        printf "\nNo SD card detected.  Enter target device path (Enter to abort): "
        read -r DEVICE || true
        [[ -n "$DEVICE" ]] \
            || die "no SD card detected.  Insert the card and re-run, or name the disk: make flash DEVICE=/dev/diskN" 2
    elif [[ "$cards" == *$'\n'* ]]; then
        python3 tools/flash_device.py list
        printf "\nMore than one SD card found.  Enter target device path: "
        read -r DEVICE || true
        [[ -n "$DEVICE" ]] || die "no device specified" 2
    else
        DEVICE_INFO="$cards"
        DEVICE="${cards%%$'\t'*}"
    fi
fi
if [[ -z "$DEVICE_INFO" ]]; then
    DEVICE_INFO=$(flash_check --device "$DEVICE") \
        || die "cannot flash $DEVICE.  'make flash-list' shows the attached disks." 2
fi
IFS=$'\t' read -r _ DEVICE_SIZE DEVICE_MODEL <<<"$DEVICE_INFO" || true
step "SD card: $DEVICE (${DEVICE_SIZE:-unknown size}, ${DEVICE_MODEL:-unknown model})"

# ── step 1: provision ────────────────────────────────────────────────────────

if [[ "$PROD_MODE" -eq 1 && "$SKIP_PROVISION" -eq 0 ]]; then
    step "Provisioning $SERIAL"
    if [[ -d "provisioning/$SERIAL" ]]; then
        warn "provisioning/$SERIAL already exists; refusing to overwrite."
        warn "Pass --skip-provision to reuse the existing bundle, or revoke first:"
        warn "    make provision-revoke SERIAL=$SERIAL"
        die "provisioning bundle exists" 2
    fi
    make provision \
        SERIAL="$SERIAL" \
        HOSTNAME="$HOSTNAME_ARG" \
        CA_CERT="$CA_CERT" \
        CA_KEY="$CA_KEY"
    ok "provisioning/$SERIAL written"
elif [[ "$PROD_MODE" -eq 1 && "$SKIP_PROVISION" -eq 1 ]]; then
    [[ -d "provisioning/$SERIAL" ]] \
        || die "--skip-provision but no bundle at provisioning/$SERIAL" 2
    step "Reusing existing bundle provisioning/$SERIAL"
fi

# ── step 2: build image ──────────────────────────────────────────────────────

IMAGE_TARGET="image-$BOARD"
IMAGE_PATH_5B=""
if is_5b; then
    resolve_5b_image
    step "Image: $IMAGE_TARGET"
elif is_5plus; then
    if [[ "$MODELS" -eq 1 ]]; then
        IMAGE_TARGET="image-orangepi-5-plus-full"
        IMAGE_PATH_5B=".state/rk3588-boot/nexusai-5plus-full.img"
    else
        IMAGE_TARGET="image-orangepi-5-plus-fit"
        IMAGE_PATH_5B=".state/rk3588-boot/nexusai-5plus-fit.img"
    fi
    step "Image: $IMAGE_TARGET"
fi
case "$BOARD" in
    arduino-ventuno-q) IMAGE_DIR=".state/board-images/arduino-ventuno-q";;
    orangepi-5b|orangepi-5-plus) IMAGE_DIR=".state/rk3588-boot";;
    *)                 IMAGE_DIR=".state/board-images/$BOARD";;
esac

# ── step 2a: KV seed (orangepi-5b / orangepi-5-plus full image) ─────────────────
# 2026-11-01: the LLM image splices .state/kv-region.bin (the baked system-prompt
# KV vectors) and REFUSES a seed generated from different agentic seed data —
# any prompt / tool / skill edit stales it.  Without a fresh seed the board
# cold-prefills (~26 min) or, with `agent synth auto` off, skips the model.
# Resolve it here so `make flash` never dies at the end of a 10-minute build.
KV_SEED_FILE="${KV_REGION_SEED:-.state/kv-region.bin}"
if is_raw_rk && [[ "$MODELS" -eq 1 ]] && [[ "$SKIP_IMAGE" -eq 0 ]]; then
    case "$KV_SEED" in
        auto|regen|stale|off) ;;
        *) die "unknown --kv-seed '$KV_SEED' (one of: auto regen stale off)" 2;;
    esac
    regen=0
    if [[ "$KV_SEED" == regen ]]; then
        regen=1
    elif [[ "$KV_SEED" == auto ]]; then
        set +e
        python3 tools/reserve_kv_region.py --check-seed "$KV_SEED_FILE"
        rc=$?
        set -e
        case "$rc" in
            0) ok "KV seed fresh: $KV_SEED_FILE";;
            3|4) regen=1;;
            *) die "KV seed check failed (rc=$rc)" 1;;
        esac
    elif [[ "$KV_SEED" == stale ]]; then
        export KV_SEED_ALLOW_STALE=1
        warn "kv_seed=stale: shipping $KV_SEED_FILE even if stale (the board may cold-prefill)"
    elif [[ "$KV_SEED" == off ]]; then
        # `off` must reach the image recipe too: otherwise a stale on-disk
        # seed is still spliced in and reserve_kv_region.py refuses the build.
        export KV_REGION_SEED=
        ok "KV seed disabled"
    fi
    if [[ "$regen" -eq 1 ]]; then
        step "Generating KV seed: make gen-kv-seed-mac (~25 min, QEMU+HVF)"
        make gen-kv-seed-mac || die "gen-kv-seed-mac failed; rerun, or flash with --kv-seed stale" 1
        ok "KV seed regenerated: $KV_SEED_FILE"
    fi
fi

# Verified-boot signing keys (2026-12-04).  Board images default to
# SKELETON_VERIFIED_BOOT=pq since cb261a53, which signs kernel + BL31 with an
# Ed25519 AND an ML-DSA-65 key; a dev flash with neither stopped at
# check-skeleton-vb-inputs.  Dev mode now makes a LAB key pair once under
# .state/boot-keys/ and reuses it on every later flash, so the public halves
# pinned into the image stay the same.  Never for production: there the
# operator passes their own keys and the Makefile check still refuses without.
# Explicit NEXUSAI_BOOT_* variables or SKELETON_VERIFIED_BOOT=0 win.
if [[ "$SKIP_IMAGE" -eq 0 && "$PROD_MODE" -eq 0 && "${SKELETON_VERIFIED_BOOT:-pq}" != 0 \
      && -z "${NEXUSAI_BOOT_SIGN_KEY_PEM:-}" ]]; then
    # Absolute: the skeleton build (cd boot/rk3588-skeleton) reads these paths.
    BOOT_KEY_DIR="$PWD/.state/boot-keys"
    mkdir -p "$BOOT_KEY_DIR" && chmod 700 "$BOOT_KEY_DIR"
    if [[ ! -f "$BOOT_KEY_DIR/boot-ed25519.pem" ]]; then
        step "Creating lab verified-boot keys in $BOOT_KEY_DIR (dev mode, kept for later flashes)"
        python3 tools/sign_ota_manifest.py keygen --out "$BOOT_KEY_DIR/boot-ed25519.pem" \
            || die "Ed25519 boot keygen failed (python 'cryptography' installed?)" 1
    fi
    if [[ ! -f "$BOOT_KEY_DIR/boot-mldsa65.pem" ]]; then
        python3 tools/sign_ota_manifest.py keygen --algorithm ml-dsa-65 --out "$BOOT_KEY_DIR/boot-mldsa65.pem" \
            || die "ML-DSA-65 boot keygen failed" 1
    fi
    export NEXUSAI_BOOT_SIGN_KEY_PEM="$BOOT_KEY_DIR/boot-ed25519.pem"
    export NEXUSAI_BOOT_MLDSA65_KEY_PEM="$BOOT_KEY_DIR/boot-mldsa65.pem"
    # The outer `make flash` already evaluated and EXPORTED the public halves
    # as empty (no key was set then), and the image build's `?=` keeps an
    # empty inherited value - so set them here from keygen's .pub companions.
    export NEXUSAI_BOOT_PUBKEY="$(xxd -p -c 256 "$BOOT_KEY_DIR/boot-ed25519.pub")"
    export NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH="$BOOT_KEY_DIR/boot-mldsa65.pub"
    [[ ${#NEXUSAI_BOOT_PUBKEY} -eq 64 ]] || die "bad Ed25519 public key in $BOOT_KEY_DIR/boot-ed25519.pub" 1
    ok "verified boot: lab keys $BOOT_KEY_DIR (back them up; images signed with other keys will not boot this card)"
fi

if [[ "$SKIP_IMAGE" -eq 0 ]]; then
    step "Building image: make $IMAGE_TARGET"
    if is_raw_rk; then
        # The RKNS / FIT image size is fixed by its layout (+ model blob LBA);
        # BOOT_IMAGE_SIZE has no meaning here, so refuse rather than ignore it.
        [[ -z "$IMAGE_SIZE" ]] || die "--image-size does not apply to $BOARD (size is fixed by the image layout)." 2
        make "$IMAGE_TARGET"
    elif [[ -n "$IMAGE_SIZE" ]]; then
        make "$IMAGE_TARGET" BOOT_IMAGE_SIZE="$IMAGE_SIZE"
    else
        make "$IMAGE_TARGET"
    fi
    ok "image built"
else
    step "Reusing existing image (--skip-image)"
fi

# Find the actual disk image — naming conventions vary slightly per board.
# We pick the first .img we find under the board's image directory.
IMAGE_PATH=""
if is_raw_rk; then
    # Exact path — .state/rk3588-boot/ holds every 5B image ever built, so
    # "first .img in the directory" would happily flash the wrong one.
    [[ -f "$IMAGE_PATH_5B" ]] \
        || die "no image at $IMAGE_PATH_5B; 'make $IMAGE_TARGET' may have failed." 1
    IMAGE_PATH="$IMAGE_PATH_5B"
elif compgen -G "$IMAGE_DIR/disk.img" >/dev/null; then
    IMAGE_PATH="$IMAGE_DIR/disk.img"
elif compgen -G "$IMAGE_DIR/*.img" >/dev/null; then
    IMAGE_PATH=$(ls "$IMAGE_DIR"/*.img | head -n 1)
fi
[[ -n "$IMAGE_PATH" && -f "$IMAGE_PATH" ]] \
    || die "no .img found under $IMAGE_DIR; image build may have failed." 1
# A new image replaces the earlier ones (2026-12-13).  Only when this run
# built it, only in this board's own image folder, and only whole-card images
# (over 64 MiB): the skeleton, DDR and kernel blobs next to them are inputs
# of the next build and stay.
# Never for the 5 Plus: its folder is the 5B's, and a 14 GiB 5B full image
# (an hour to rebuild) must not go because a 5 Plus card was written.
if [[ "$SKIP_IMAGE" -eq 0 && "$KEEP_IMAGE" != 1 ]] && ! is_5plus; then
    while IFS= read -r old; do
        [[ "$old" -ef "$IMAGE_PATH" ]] && continue
        warn "deleting earlier image $old ($(du -h "$old" | cut -f1))"
        rm -f -- "$old"
    done < <(find "$IMAGE_DIR" -maxdepth 1 -type f \( -name '*.img' -o -name '*.img.xz' \) -size +64M 2>/dev/null)
fi
IMAGE_BYTES=$(wc -c < "$IMAGE_PATH" | tr -d ' ')
ok "image: $IMAGE_PATH ($(python3 -c "import sys; b=int(sys.argv[1]); \
    print(f'{b/(1024**3):.2f} GiB' if b>=1024**3 else f'{b/(1024**2):.1f} MiB')" "$IMAGE_BYTES"))"

# ── step 3: re-check device ──────────────────────────────────────────────────
# The build can take long enough for the card to be pulled or renumbered.

DEVICE_INFO=$(flash_check --device "$DEVICE") \
    || die "$DEVICE is no longer usable after the build.  Re-insert the card and re-run: scripts/flash.sh --skip-image --device /dev/diskN" 2
IFS=$'\t' read -r _ DEVICE_SIZE DEVICE_MODEL <<<"$DEVICE_INFO" || true

# ── step 4: confirm ──────────────────────────────────────────────────────────

if [[ "$SKIP_CONFIRM" -eq 0 ]]; then
    cat <<EOF

${BOLD}── Confirm flash ──${RESET}
  Board:    $BOARD
  Image:    $IMAGE_PATH
  Device:   $DEVICE     ${RED}${BOLD}(this WILL be overwritten)${RESET}
  Disk:     ${DEVICE_SIZE:-unknown size}, ${DEVICE_MODEL:-unknown model}
EOF
    if [[ "$WIPE_FS_VOLUME" -eq 1 ]]; then
        printf "  Data vol: ${RED}${BOLD}WIPED (recordings, users, audit chain)${RESET}\n"
    else
        printf "  Data vol: kept\n"
    fi
    if [[ "$DEVICE_FROM_CONFIG" -eq 1 ]]; then
        printf "  ${YELLOW}device came from %s - disk numbers change on replug; check the disk above${RESET}\n" "$FLASH_CONFIG_FILE"
    fi
    if [[ "$PROD_MODE" -eq 1 ]]; then
        printf "  Identity: %s (provisioning/%s/)\n" "$SERIAL" "$SERIAL"
    else
        printf "  Identity: ${YELLOW}none — dev/bench mode${RESET}\n"
    fi
    printf "\nProceed? [yes/no]: "
    read -r answer
    [[ "$answer" == "yes" ]] || die "aborted by operator" 2
fi

# ── step 5: flash ────────────────────────────────────────────────────────────

step "Flashing"
# 2026-10-28: flash_device.py's default verify window is the first 16 MiB —
# that covers the kernel but NOT the model pack (primary blob at LBA 262144 =
# 128 MiB, planner blob at 3 GiB). A truncated/short write therefore passed
# verification and the board later failed the console-ready autoload with
# pack-read-failed (field report 2026-10-28). For the full 5B image, read
# back and hash the WHOLE image (about 14 GiB with the MoE packs: minutes).
verify_bytes_args=()
# The 5 Plus FIT starts at 8 MiB and its kernel runs past 16 MiB: verify the
# whole image there too (36 MiB kernel only, about 14 GiB with the models).
if { is_5b && [[ "$MODELS" -eq 1 ]]; } || is_5plus; then
    img_size=$(stat -f%z "$IMAGE_PATH" 2>/dev/null || stat -c%s "$IMAGE_PATH")
    verify_bytes_args=(--verify-bytes "$img_size")
fi
flash_args=(--image "$IMAGE_PATH" --device "$DEVICE" --confirm "${verify_bytes_args[@]}")
if [[ "$PROD_MODE" -eq 1 ]]; then
    flash_args+=(--serial "$SERIAL")
fi
if [[ "$ALLOW_LARGE" -eq 1 ]]; then
    flash_args+=(--allow-large)
fi
# No --yes here: flash_device.py's typed WIPE prompt is the confirmation, and
# --skip-confirm (the yes/no above) must not also skip a data-volume wipe.
if [[ "$WIPE_FS_VOLUME" -eq 1 ]]; then
    flash_args+=(--wipe-fs-volume)
fi

# Raw-block writes need root on BOTH platforms: Linux /dev/sdX and macOS
# /dev/rdiskN alike reject an unprivileged dd with EACCES (macOS does NOT
# prompt via Authorization Services for this).  Escalate rather than let the
# write fail halfway through the head-metadata wipe.
#
# Invoke the *absolute* python3 we resolved above: sudo resets PATH, so a bare
# `python3` under sudo would silently pick /usr/bin/python3 instead of the
# caller's virtualenv.
PYTHON_BIN="$(command -v python3)"
if [[ "$EUID" -ne 0 ]]; then
    if command -v sudo >/dev/null 2>&1; then
        warn "raw-block writes need root; running flash via sudo."
        sudo -E "$PYTHON_BIN" tools/flash_device.py flash "${flash_args[@]}"
    else
        die "raw-block writes need root; rerun as root or install sudo." 1
    fi
else
    "$PYTHON_BIN" tools/flash_device.py flash "${flash_args[@]}"
fi
ok "flash complete"

# The card was written and read back: the host copy is no longer needed.
# `--skip-image` runs keep theirs (the operator is reusing it on purpose).
if [[ "$KEEP_IMAGE" != 1 && "$SKIP_IMAGE" -eq 0 ]]; then
    freed=$(du -h "$IMAGE_PATH" | cut -f1)
    rm -f -- "$IMAGE_PATH" && ok "deleted the flashed image ($freed freed; --keep-image keeps it)"
fi

# ── step 6: eject ────────────────────────────────────────────────────────────

if [[ "$KEEP_MOUNTED" -eq 0 ]]; then
    step "Ejecting $DEVICE"
    case "$(uname)" in
        Darwin)
            if command -v diskutil >/dev/null 2>&1; then
                diskutil eject "$DEVICE" || warn "diskutil eject failed; remove the card manually."
            fi
            ;;
        Linux)
            sync
            if command -v udisksctl >/dev/null 2>&1; then
                udisksctl power-off -b "$DEVICE" 2>/dev/null \
                    || warn "udisksctl power-off failed; remove the card manually."
            fi
            ;;
        *)
            warn "unknown platform $(uname); remove the card manually."
            ;;
    esac
fi

# ── done ─────────────────────────────────────────────────────────────────────

cat <<EOF

${GREEN}${BOLD}── done ──${RESET}
EOF
if [[ "$PROD_MODE" -eq 1 ]]; then
    cat <<EOF
The flashed card carries the per-device identity from
provisioning/$SERIAL/.  At first boot the kernel will move the
identity into the encrypted filesystem and remove the boot-partition
copy.

Audit row appended to: state/flash/flash-manifest.json

Next:
  - Remove the card if it's still in the slot.
  - Insert into $BOARD; power on.
  - Once the device is up, verify production posture:
      ssh root@<device-ip>
      hipaa status
      server-pin status
      security
EOF
else
    cat <<EOF
The flashed card has NO per-device identity (--dev mode).  Production
deployment requires running this script with --serial / --hostname /
--ca-cert / --ca-key.

Audit row appended to: state/flash/flash-manifest.json

Next:
  - Remove the card if it's still in the slot.
  - Insert into $BOARD; power on.
EOF
fi
