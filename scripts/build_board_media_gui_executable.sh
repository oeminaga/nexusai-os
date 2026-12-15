#!/bin/bash

set -euo pipefail

usage() {
	cat <<'EOF'
Usage:
  build_board_media_gui_executable.sh [options]

Build a no-Python-runtime executable for the NexusAI board media GUI wizard.

The generated executable still expects to run from a NexusAI OS checkout, or
with NEXUSAI_MEDIA_REPO=/path/to/OS set, because the GUI delegates real work to
the repository's scripts/prepare_board_media.sh implementation.

Options:
  --name <name>           Executable/app name (default: NexusAIMediaWizard)
  --output-dir <dir>      Output directory (default: dist)
  --work-dir <dir>        PyInstaller build/spec work directory (default: .state/gui-executable)
  --python <path>         Python used at build time (default: python3)
  --install-deps          Install PyInstaller into an isolated build virtualenv if missing
  --dry-run               Print the build command without executing it
  --clean                 Remove previous PyInstaller build artifacts first
EOF
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
APP_NAME="NexusAIMediaWizard"
OUTPUT_DIR="dist"
WORK_DIR=".state/gui-executable"
PYTHON_BIN="${PYTHON:-python3}"
INSTALL_DEPS=0
DRY_RUN=0
CLEAN=0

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
		--name)
			APP_NAME="$2"
			shift 2
			;;
		--output-dir)
			OUTPUT_DIR="$2"
			shift 2
			;;
		--work-dir)
			WORK_DIR="$2"
			shift 2
			;;
		--python)
			PYTHON_BIN="$2"
			shift 2
			;;
		--install-deps)
			INSTALL_DEPS=1
			shift
			;;
		--dry-run)
			DRY_RUN=1
			shift
			;;
		--clean)
			CLEAN=1
			shift
			;;
		-h|--help)
			usage
			exit 0
			;;
		*)
			echo "build_board_media_gui_executable: unknown argument: $1" >&2
			usage >&2
			exit 1
			;;
	esac
done

cd "$REPO_ROOT"

if [[ "$CLEAN" -eq 1 ]]; then
	run_cmd rm -rf "$WORK_DIR" "$OUTPUT_DIR/$APP_NAME" "$OUTPUT_DIR/$APP_NAME.app"
fi

PYINSTALLER_ARGS=(
	--onefile
	--windowed
	--name "$APP_NAME"
	--distpath "$OUTPUT_DIR"
	--workpath "$WORK_DIR/build"
	--specpath "$WORK_DIR/spec"
	"$SCRIPT_DIR/prepare_board_media_gui.py"
)

if command -v pyinstaller >/dev/null 2>&1; then
	BUILD_CMD=(pyinstaller "${PYINSTALLER_ARGS[@]}")
else
	if "$PYTHON_BIN" -m PyInstaller --version >/dev/null 2>&1; then
		BUILD_CMD=("$PYTHON_BIN" -m PyInstaller "${PYINSTALLER_ARGS[@]}")
	elif [[ "$INSTALL_DEPS" -eq 1 ]]; then
		VENV_DIR="$WORK_DIR/venv"
		VENV_PYTHON="$VENV_DIR/bin/python"
		run_cmd "$PYTHON_BIN" -m venv "$VENV_DIR"
		run_cmd "$VENV_PYTHON" -m pip install --upgrade pip pyinstaller
		BUILD_CMD=("$VENV_PYTHON" -m PyInstaller "${PYINSTALLER_ARGS[@]}")
	else
		if [[ "$DRY_RUN" -eq 0 ]]; then
			echo "build_board_media_gui_executable: PyInstaller not found" >&2
			echo "build_board_media_gui_executable: rerun with --install-deps, or install PyInstaller on the build machine" >&2
			exit 1
		fi
		BUILD_CMD=("$PYTHON_BIN" -m PyInstaller "${PYINSTALLER_ARGS[@]}")
	fi
fi

echo "build_board_media_gui_executable: runtime note"
echo "  The executable does not require Python at runtime."
echo "  Run it from the NexusAI OS checkout, or set NEXUSAI_MEDIA_REPO=$REPO_ROOT."
echo "  Output directory: $OUTPUT_DIR"

run_cmd "${BUILD_CMD[@]}"

if [[ "$DRY_RUN" -eq 0 ]]; then
	echo "build_board_media_gui_executable: complete"
	echo "  macOS app or executable is under: $OUTPUT_DIR"
fi
