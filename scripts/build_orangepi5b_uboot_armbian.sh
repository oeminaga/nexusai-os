#!/bin/bash

if [[ -z "${NEXUSAI_BASH5_REEXEC:-}" && "${BASH_VERSINFO[0]:-0}" -lt 5 ]]; then
	for bash_candidate in /opt/homebrew/bin/bash /usr/local/bin/bash; do
		if [[ -x "$bash_candidate" ]] && [[ "$($bash_candidate -c 'printf %s "${BASH_VERSINFO[0]}"')" -ge 5 ]]; then
			export NEXUSAI_BASH5_REEXEC=1
			exec "$bash_candidate" "$0" "$@"
		fi
	done
fi

set -euo pipefail

PATH="/opt/homebrew/bin:/opt/homebrew/opt/coreutils/libexec/gnubin:/usr/local/bin:/usr/local/opt/coreutils/libexec/gnubin:$PATH"
export PATH

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

ARMBIAN_BUILD_DIR="$REPO_ROOT/.state/armbian-build"
OUT_DIR="$REPO_ROOT/.state/rockchip-bootloader/orangepi5b-built"
BOARD="orangepi5b"
BRANCH="edge"
RELEASE="bookworm"
DRY_RUN=0
SKIP_CLONE=0
NO_EXTRACT=0
ALLOW_CACHE=0

usage() {
	cat <<'EOF'
Usage:
  build_orangepi5b_uboot_armbian.sh [options]

Build Orange Pi 5B U-Boot from source with Armbian's build framework, then
extract the resulting idbloader.img and u-boot.itb into a NexusAI bootloader
artifact directory.

Options:
  --armbian-build-dir <dir>  Armbian build checkout (default: .state/armbian-build)
  --out <dir>                Output artifact directory (default: .state/rockchip-bootloader/orangepi5b-built)
  --branch <branch>          Armbian branch (default: edge)
  --release <release>        Armbian release value for CLI config (default: bookworm)
  --skip-clone               Require --armbian-build-dir to already exist
	--allow-cache              Allow Armbian to reuse remote/local cached U-Boot artifacts
  --no-extract               Stop after building the .deb
  --dry-run                  Print commands without executing them

The generated U-Boot package is expected to be named:
  output/debs/linux-u-boot-orangepi5b-edge_*.deb

Armbian performs the actual source build and may relaunch under Docker or sudo.
On macOS, install and start Docker Desktop before running the non-dry-run build.
EOF
}

run_cmd() {
	printf '+'
	printf ' %q' "$@"
	printf '\n'
	if [[ "$DRY_RUN" -eq 0 ]]; then
		"$@"
	fi
}

while [[ $# -gt 0 ]]; do
	case "$1" in
		--armbian-build-dir)
			ARMBIAN_BUILD_DIR="$2"
			shift 2
			;;
		--out)
			OUT_DIR="$2"
			shift 2
			;;
		--branch)
			BRANCH="$2"
			shift 2
			;;
		--release)
			RELEASE="$2"
			shift 2
			;;
		--skip-clone)
			SKIP_CLONE=1
			shift
			;;
		--allow-cache)
			ALLOW_CACHE=1
			shift
			;;
		--no-extract)
			NO_EXTRACT=1
			shift
			;;
		--dry-run)
			DRY_RUN=1
			shift
			;;
		-h|--help)
			usage
			exit 0
			;;
		*)
			echo "build_orangepi5b_uboot_armbian: unknown argument: $1" >&2
			usage >&2
			exit 2
			;;
	esac
done

if [[ "$DRY_RUN" -eq 0 ]]; then
	command -v git >/dev/null 2>&1 || { echo "build_orangepi5b_uboot_armbian: git not found" >&2; exit 1; }
	if [[ "$(uname -s)" != "Linux" ]] && ! command -v docker >/dev/null 2>&1; then
		echo "build_orangepi5b_uboot_armbian: Armbian source builds need Linux or Docker; Docker was not found" >&2
		exit 1
	fi
fi

if [[ ! -d "$ARMBIAN_BUILD_DIR/.git" ]]; then
	if [[ "$SKIP_CLONE" -eq 1 ]]; then
		echo "build_orangepi5b_uboot_armbian: Armbian build checkout not found: $ARMBIAN_BUILD_DIR" >&2
		exit 1
	fi
	run_cmd mkdir -p "$(dirname "$ARMBIAN_BUILD_DIR")"
	run_cmd git clone https://github.com/armbian/build.git "$ARMBIAN_BUILD_DIR"
fi

echo "build_orangepi5b_uboot_armbian: building BOARD=$BOARD BRANCH=$BRANCH RELEASE=$RELEASE"
compile_args=(
	./compile.sh uboot
	BOARD="$BOARD"
	BRANCH="$BRANCH"
	RELEASE="$RELEASE"
	BUILD_MINIMAL="yes"
	BUILD_DESKTOP="no"
	KERNEL_CONFIGURE="no"
	SHARE_LOGS="no"
)
if [[ "$ALLOW_CACHE" -eq 0 ]]; then
	compile_args+=(ARTIFACT_IGNORE_CACHE="yes")
fi
(
	cd "$ARMBIAN_BUILD_DIR"
	run_cmd "${compile_args[@]}"
)

if [[ "$NO_EXTRACT" -eq 1 || "$DRY_RUN" -eq 1 ]]; then
	exit 0
fi

deb_path="$(find "$ARMBIAN_BUILD_DIR/output/debs" -type f -name "linux-u-boot-${BOARD}-${BRANCH}_*.deb" | sort | tail -1)"
if [[ -z "$deb_path" ]]; then
	echo "build_orangepi5b_uboot_armbian: built .deb not found under $ARMBIAN_BUILD_DIR/output/debs" >&2
	exit 1
fi

echo "build_orangepi5b_uboot_armbian: package -> $deb_path"
bash "$SCRIPT_DIR/fetch_orangepi5_uboot_armbian.sh" --deb "$deb_path" --out "$OUT_DIR"
echo "build_orangepi5b_uboot_armbian: artifacts -> $OUT_DIR"
