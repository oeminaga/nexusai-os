#!/usr/bin/env bash
# run_python_tests.sh — Run EdgeOS Python unit tests via the local MicroPython binary
#
# Usage:
#   ./tests/python/run_python_tests.sh          # run all tests
#   ./tests/python/run_python_tests.sh -v        # verbose (show interpreter output)
#   ./tests/python/run_python_tests.sh -f test_arithmetic.py   # run one file

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
MP="$REPO_ROOT/third_party/micropython/ports/unix/build-standard/micropython"

VERBOSE=0
FILTER=""
HOST_ONLY_TESTS=(
    "test_rng_capture.py"
    "test_hospital_servers.py"
    "test_world_sam_lint.py"
    "test_time_shim.py"
    "test_pip_support.py"
    "test_sshd_hardening_cli.py"
    "test_clininject.py"
    "test_edgebench.py"
    "test_nxdev.py"
    "test_nxdrv.py"
    "test_pack_llm_v2.py"
    "test_gguf_to_nxllm.py"
    "test_moe_pack_streaming.py"
    "test_gen_safety_signal_table.py"
    "test_gen_board_desc.py"
    "test_med_agent_bench.py"
    "test_py_app.py"
    "test_device_model.py"
    "test_fs_read_whole.py"
    "test_remote_search.py"
    "test_records.py"
    "test_results.py"
    "test_medical_lab_hospital.py"
    "test_gen_int8_blob.py"
    "test_append_pack_to_image.py"
    "test_family_fixtures.py"
    "test_rk3588_sdimage.py"
    "test_ota_skeleton_sim.py"
    "test_sign_boot_image.py"
    "test_build_agentic_bundle.py"
    "test_nxui_check.py"
    "test_kv_seed_tools.py"
    "test_check_third_party.py"
    "test_check_site.py"
    "test_check_license_integrity.py"
    "test_check_images.py"
    "test_gen_site.py"
    "test_images_tools.py"
    "test_font_to_pack.py"
    "test_sklearn_export.py"
    "test_sklearn_export_extended.py"
    "test_sklearn_export_families.py"
    "test_sklearn_export_ensembles.py"
    "test_sklearn_export_gaussian.py"
    # Needs the kernel `_time` native through micropython_port/time.py: runs
    # under CPython and on the device (make test-voice-python), not here.
    "test_asyncio.py"
)

while [[ $# -gt 0 ]]; do
    case "$1" in
        -v|--verbose) VERBOSE=1; shift ;;
        -f|--filter)  FILTER="$2"; shift 2 ;;
        *)            echo "Usage: $0 [-v] [-f <file>]"; exit 1 ;;
    esac
done

if [[ ! -x "$MP" ]]; then
    echo "ERROR: MicroPython binary not found at $MP"
    echo "Build it first with: make -C third_party/micropython/ports/unix MICROPY_PY_FFI=0 MICROPY_PY_BTREE=0"
    exit 1
fi

# Expose micropython_port/ as a module search path so the Unix test binary
# can find numpy.py and pandas.py (same files embedded in the kernel build).
export MICROPYPATH="$REPO_ROOT/micropython_port"

PASS=0
FAIL=0
ERRORS=()

run_test() {
    local f="$1"
    local name
    name="$(basename "$f" .py)"

    local base
    base="$(basename "$f")"

    for host_only in "${HOST_ONLY_TESTS[@]}"; do
        if [[ "$base" == "$host_only" ]]; then
            return
        fi
    done

    # A test that imports a CPython-only module is a host test by
    # construction (first public CI run, 2026-12-14: 34 such files had never
    # been added to HOST_ONLY_TESTS and failed here with ImportError or a
    # SyntaxError).  This suite is the MicroPython one; host tests run under
    # python3 / pytest from their own Make targets and CI steps.
    if grep -qE '^[[:space:]]*(from|import) (__future__|pathlib|importlib|unittest|subprocess|shutil|tempfile|argparse|pytest)([[:space:].]|$)' "$f"; then
        return
    fi

    if [[ -n "$FILTER" && "$name" != "$FILTER" && "$(basename "$f")" != "$FILTER" ]]; then
        return
    fi

    local output
    local rc=0
    output=$("$MP" "$f" 2>&1) || rc=$?

    if [[ $rc -eq 0 && "$output" == *"PASS:"* ]]; then
        echo "  PASS  $name"
        [[ $VERBOSE -eq 1 ]] && echo "$output" | grep -v "^PASS:"
        PASS=$((PASS + 1))
    else
        echo "  FAIL  $name"
        echo "  ---- output ----"
        echo "$output" | sed 's/^/    /'
        echo "  ----------------"
        FAIL=$((FAIL + 1))
        ERRORS+=("$name")
    fi
}

echo ""
echo "EdgeOS Python Test Suite"
echo "Runtime: $MP"
echo "Tests:   $SCRIPT_DIR"
echo "─────────────────────────────────────────"

for f in "$SCRIPT_DIR"/test_*.py; do
    run_test "$f"
done

echo "─────────────────────────────────────────"
echo "Results: $PASS passed, $FAIL failed"

if [[ $FAIL -gt 0 ]]; then
    echo "Failed: ${ERRORS[*]}"
    exit 1
fi
echo ""
