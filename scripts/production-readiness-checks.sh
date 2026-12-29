#!/usr/bin/env bash
# Production readiness checks for NexusAI OS.
#
# This script is intentionally stricter than a smoke test: it verifies buildable
# source state and records release blockers that cannot be fixed by automation,
# such as missing external TLS audit evidence or missing device-specific keys.

set -u

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(dirname "$SCRIPT_DIR")"

OUTPUT_FILE=""
RUN_BUILD=0
ALLOW_BLOCKERS=0
VERBOSE=0
# Executed-evidence inputs (CI gap plan Task 18, 2026-09-29): the gate used to
# pass on source-string markers and on the SBOM generator's own filename
# (testing-ci-release-14, APPX:testing-ci-release-v01).
EVIDENCE_FILE="$REPO_ROOT/dist/evidence/ci-results.json"
BOARD_EVIDENCE_FILE="$REPO_ROOT/docs/evidence/board/manifest.json"
SBOM_DIR="$REPO_ROOT/dist/sbom"
RECORD="$REPO_ROOT/tools/ci/record_results.py"
# Evidence vouches only for the commit it names (2026-10-01, CI final review
# I4): default HEAD of this checkout, which must also have no uncommitted
# tracked changes.  --evidence-commit overrides it for tests and for an
# offline review of a known commit.
EVIDENCE_COMMIT=""

PASSED=0
WARNINGS=0
FAILURES=0
BLOCKERS=0

usage() {
    cat <<'EOF'
Usage: bash scripts/production-readiness-checks.sh [options]

Options:
  --run-build          Run the production-gate cargo check.
  --allow-blockers     Return success when only release blockers are present.
                       Useful for non-gating CI visibility jobs.
  --output=PATH        Write a machine-readable JSON summary.
  --verbose            Print extra context for manual review.
  --evidence=PATH      CI evidence (default dist/evidence/ci-results.json).
  --board-evidence=PATH Board evidence manifest (default docs/evidence/board/manifest.json).
  --sbom-dir=PATH      Generated SBOM root (default dist/sbom).
  --device-env=FILE    Source a factory env file (NEXUSAI_* per-device paths).
  --evidence-commit=SHA Commit the evidence must name (default: HEAD, clean tree).
  --help               Show this help.

Exit codes:
  0  Checks completed and the chosen mode allows the result.
  1  Mechanical failure or release blocker in strict gate mode.
EOF
}

say() {
    printf '%s\n' "$*"
}

pass() {
    PASSED=$((PASSED + 1))
    say "PASS: $1"
}

warn() {
    WARNINGS=$((WARNINGS + 1))
    say "WARN: $1"
}

fail() {
    FAILURES=$((FAILURES + 1))
    say "FAIL: $1"
}

blocker() {
    BLOCKERS=$((BLOCKERS + 1))
    say "BLOCKER: $1"
}

has_literal() {
    grep -Fq "$1" "$2" 2>/dev/null
}

has_regex() {
    grep -Eq "$1" "$2" 2>/dev/null
}

require_file() {
    if [ -f "$REPO_ROOT/$1" ]; then
        pass "$1 exists"
        return 0
    fi
    fail "$1 is missing"
    return 1
}

evidence_test() {
    python3 "$RECORD" query --evidence "$EVIDENCE_FILE" --commit "$EVIDENCE_COMMIT" --test "$1" >/dev/null 2>&1
}

evidence_suite() {
    python3 "$RECORD" query --evidence "$EVIDENCE_FILE" --commit "$EVIDENCE_COMMIT" --suite "$1" >/dev/null 2>&1
}

# PASS only on an executed test; a source marker alone is a WARN, never a PASS.
executed_or_marker() {
    local desc="$1" test="$2" literal="$3" file="$4"
    if evidence_test "$test"; then
        pass "$desc (executed: $test)"
    elif has_literal "$literal" "$REPO_ROOT/$file"; then
        warn "$desc: source marker only in $file; no executed evidence for $test"
    else
        fail "$desc: neither executed evidence ($test) nor the source marker in $file"
    fi
}

# No executed test exists yet: say so, name the owner, never PASS.
marker_only() {
    local desc="$1" literal="$2" file="$3" owner="$4"
    if has_literal "$literal" "$REPO_ROOT/$file"; then
        warn "$desc: source marker only in $file (no executed test yet; owner $owner)"
    else
        fail "$desc: source marker missing from $file"
    fi
}

check_toolchain() {
    say "== Toolchain =="

    command -v cargo >/dev/null 2>&1 && pass "cargo is available" || fail "cargo is not available"
    command -v rustup >/dev/null 2>&1 && pass "rustup is available" || warn "rustup is not available"

    if command -v rustup >/dev/null 2>&1; then
        rustup target list --installed 2>/dev/null | grep -Fxq "aarch64-unknown-none" \
            && pass "aarch64-unknown-none target is installed" \
            || fail "aarch64-unknown-none target is not installed"
    fi

    command -v qemu-system-aarch64 >/dev/null 2>&1 \
        && pass "qemu-system-aarch64 is available" \
        || warn "qemu-system-aarch64 is not available; runtime validation cannot run"

    command -v expect >/dev/null 2>&1 \
        && pass "expect is available" \
        || warn "expect is not available; UART integration tests cannot run"
}

check_build() {
    say "== Build Gate =="

    if [ "$RUN_BUILD" -ne 1 ]; then
        warn "cargo check was skipped; pass --run-build for a gating build check"
        return
    fi

    if (cd "$REPO_ROOT" && cargo check -q --target aarch64-unknown-none --features agentic-os,display-virtio-gpu); then
        pass "agentic QEMU kernel feature set compiles"
    else
        fail "agentic QEMU kernel feature set does not compile"
    fi
}

check_release_docs() {
    say "== Release Documentation =="

    require_file "README.md"
    require_file "docs/PRODUCTION_READINESS.md"
    require_file "docs/PRODUCTION_DEPLOY.md"
    require_file "docs/security/THREAT_MODEL_REFRESH.md"
    require_file "SECURITY.md"

    has_literal "docs/PRODUCTION_READINESS.md" "$REPO_ROOT/README.md" \
        && pass "README links the production readiness gate" \
        || fail "README does not link docs/PRODUCTION_READINESS.md"

    has_literal "Status:** Blocked" "$REPO_ROOT/docs/PRODUCTION_READINESS.md" \
        && pass "production readiness status is explicitly blocked" \
        || fail "production readiness status is not explicit"

    has_literal "BLOCKS PRODUCTION" "$REPO_ROOT/docs/security/THREAT_MODEL_REFRESH.md" \
        && blocker "external TLS audit is still marked as blocking production" \
        || pass "threat model no longer marks TLS as blocking production"

    if [ -f "$REPO_ROOT/docs/security/TLS_EXTERNAL_AUDIT.md" ] \
        && has_regex 'Status:[[:space:]]*(Passed|Complete|Accepted)' "$REPO_ROOT/docs/security/TLS_EXTERNAL_AUDIT.md"; then
        pass "external TLS audit evidence is present"
    else
        blocker "missing passing external TLS audit evidence at docs/security/TLS_EXTERNAL_AUDIT.md"
    fi
}

check_configuration() {
    say "== Production Configuration =="

    require_file "branding.yaml" || return

    has_regex '^device_name:[[:space:]]*"[^"[:space:]][^"]*"' "$REPO_ROOT/branding.yaml" \
        && pass "device_name is configured" \
        || fail "device_name is empty or missing"

    has_regex '^display_name:[[:space:]]*"[^"]+"' "$REPO_ROOT/branding.yaml" \
        && pass "display_name is configured" \
        || fail "display_name is empty or missing"

    has_literal "fs_encryption: true" "$REPO_ROOT/branding.yaml" \
        && pass "filesystem encryption is enabled" \
        || blocker "fs_encryption must be true for production"

    # Per-device identity (2026-12-12): build.rs takes each of these from
    # its NEXUSAI_* environment override first and branding.yaml second
    # (tools/provision_device.py writes the files, a factory env file names
    # them - deploy/production/device.env.example, --device-env=FILE), so
    # the gate reads the SAME precedence and checks the files exist.
    local strategy
    strategy="$(cfg_value fs_key_persistence_strategy NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY)"
    [ "$strategy" = "provisioned-hmac" ] \
        && pass "filesystem uses provisioned persistent key strategy" \
        || blocker "production images need fs_key_persistence_strategy=provisioned-hmac with manufacturing-time seed injection"

    cfg_file_check tls_cert_pem NEXUSAI_TLS_CERT_PEM_PATH "device TLS certificate" \
        "tls_cert_pem is empty; production must not use fallback/self-signed TLS identity"
    cfg_file_check tls_key_pem NEXUSAI_TLS_KEY_PEM_PATH "device TLS private key" \
        "tls_key_pem is empty; production must use a device-specific TLS key"
    cfg_file_check ssh_host_key NEXUSAI_SSH_HOST_KEY_PATH "persistent SSH host key" \
        "ssh_host_key is empty; production must not generate an ephemeral SSH host identity every boot"

    # A self-signed device certificate is a bench identity only
    # (provision_device.py self-signed flow).
    local cert
    cert="$(cfg_value tls_cert_pem NEXUSAI_TLS_CERT_PEM_PATH)"
    if [ -n "$cert" ] && [ -f "$(abs_path "$cert")" ] && command -v openssl >/dev/null 2>&1; then
        local subj iss
        subj="$(openssl x509 -in "$(abs_path "$cert")" -noout -subject 2>/dev/null | sed 's/^subject=//')"
        iss="$(openssl x509 -in "$(abs_path "$cert")" -noout -issuer 2>/dev/null | sed 's/^issuer=//')"
        if [ -n "$subj" ] && [ "$subj" = "$iss" ]; then
            blocker "device TLS certificate is self-signed; use the csr or ca-signed flow of tools/provision_device.py"
        else
            pass "device TLS certificate is issued by a CA"
        fi
    fi
}

# Value of branding.yaml key $1, overridden by environment variable $2.
cfg_value() {
    local v="${!2:-}"
    if [ -z "$v" ]; then
        v="$(grep -E "^$1:" "$REPO_ROOT/branding.yaml" 2>/dev/null | head -n 1 \
            | sed -E 's/^[^:]+:[[:space:]]*"?([^"]*)"?.*$/\1/')"
    fi
    printf '%s' "$v"
}

abs_path() {
    case "$1" in /*) printf '%s' "$1" ;; *) printf '%s/%s' "$REPO_ROOT" "$1" ;; esac
}

cfg_file_check() {
    local v
    v="$(cfg_value "$1" "$2")"
    if [ -z "$v" ]; then
        blocker "$4"
    elif [ ! -s "$(abs_path "$v")" ]; then
        blocker "$3 path $v does not exist or is empty"
    else
        pass "$3 path is configured ($v)"
    fi
}

check_kernel_hardening() {
    say "== Kernel Hardening Markers =="

    require_file "src/main.rs" || return

    has_literal "const QUIET_BOOT_LOGS: bool = true" "$REPO_ROOT/src/main.rs" \
        && pass "quiet boot logs are enabled" \
        || warn "QUIET_BOOT_LOGS is not true"

    has_literal "const ENABLE_BOOT_VIDEO_AUTOPLAY: bool = false" "$REPO_ROOT/src/main.rs" \
        && pass "boot video autoplay is disabled" \
        || blocker "ENABLE_BOOT_VIDEO_AUTOPLAY must be false for production"

    has_literal "const ENABLE_RUNTIME_HEARTBEAT_LOGS: bool = false" "$REPO_ROOT/src/main.rs" \
        && pass "runtime heartbeat logs are disabled" \
        || warn "runtime heartbeat logs are enabled"

    # Test-only fault paths (2026-12-12): the old periodic supervisor fault
    # (SUPERVISOR_FAULT_INJECT_EVERY) was removed from src/main.rs; what is
    # left are Cargo features that must never reach a shipped bundle.
    if ! grep -q "SUPERVISOR_FAULT_INJECT" "$REPO_ROOT/src/main.rs" \
        && python3 "$REPO_ROOT/tools/ci/check_release_features.py" >/dev/null 2>&1; then
        pass "no fault injection or lab-only feature in the shipped bundles"
    else
        blocker "supervisor fault injection or a test-only feature reaches a shipped bundle (tools/ci/check_release_features.py)"
    fi

    # Both getrandom hooks must take the fail-closed CSPRNG path and
    # main.rs must not call the LCG (the old marker was the infallible
    # `kernel::rng::getrandom(buf);`, replaced by try_getrandom).
    if [ "$(grep -c 'kernel::rng::try_getrandom(' "$REPO_ROOT/src/main.rs")" -ge 2 ] \
        && ! grep -q "simple_prng" "$REPO_ROOT/src/main.rs"; then
        pass "Rust getrandom hooks use the fail-closed kernel CSPRNG"
    else
        blocker "Rust getrandom hook must not use the legacy simple_prng path"
    fi
}

check_security_sources() {
    say "== Security Source Checks =="

    require_file "src/kernel/tls.rs"
    require_file "src/kernel/tls_client.rs"
    require_file "src/kernel/sshd.rs"
    require_file "src/kernel/ota.rs"
    require_file "src/kernel/fs.rs"
    # The RNG was refactored from a single file to a directory module
    # (`rng/mod.rs` + `rng/health.rs`).  Accept either layout.
    if [ -f "$REPO_ROOT/src/kernel/rng.rs" ] || [ -f "$REPO_ROOT/src/kernel/rng/mod.rs" ]; then
        pass "src/kernel/rng (module) exists"
    else
        fail "src/kernel/rng module is missing"
    fi

    marker_only "server TLS advertises TLS_CHACHA20_POLY1305_SHA256" \
        "const CIPHER_SUITE: [u8; 2] = [0x13, 0x03]" "src/kernel/tls.rs" "KEYS"
    executed_or_marker "server TLS pin manifest fails closed and is audited" \
        "tls_pin_real_tests::client_pin_manifest_paths_are_fail_closed_and_audited" \
        "client_cert_verified" "src/kernel/tls.rs"
    executed_or_marker "SSH brute-force lockout (3 failures / 300 s)" \
        "sshd_throttle_tests::third_failure_blocks_for_lockout_secs" \
        "pub const AUTH_MAX_FAILURES: u8 = 3" "src/kernel/sshd_throttle.rs"
    if evidence_suite "qemu:test-sshd"; then
        pass "SSH lockout exercised end-to-end with an OpenSSH client (qemu:test-sshd)"
    else
        warn "SSH lockout not exercised end-to-end (no passing qemu:test-sshd evidence)"
    fi
    # KEYS (ba298e9) moved the password compare into the keyed verifier in
    # ssh_auth_format.rs; the old sshd.rs marker became a hard FAIL.
    # No executed test measures timing; the verifier's exactness test is not
    # evidence of constant time (CI final review I5, 2026-10-01).
    marker_only "SSH password verifier compares in constant time" \
        "pub fn ct_eq_32" "src/kernel/ssh_auth_format.rs" "KEYS"
    executed_or_marker "keystore wrap/unwrap are audited" \
        "keystore_audit_tests::keystore_wrap_unwrap_emit_audit_rows" "keystore_wrap" "src/kernel/keystore.rs"
    executed_or_marker "crypto primitives match FIPS 180-4 / RFC 4231 known answers" \
        "crypto_real_tests::hmac_sha256_rfc4231_case2" "pub fn hmac_sha256" "src/kernel/crypto.rs"
    marker_only "OTA persistence sequence counter" "PERSISTENCE_SEQUENCE_COUNTER" "src/kernel/ota.rs" "OTA"
    marker_only "OTA rollback guard" "ROLLBACK_PENDING" "src/kernel/ota.rs" "OTA"
    marker_only "filesystem encryption cipher" "ChaCha20" "src/kernel/fs.rs" "EFS2"

    if has_literal "Server certificate chain verification is not performed" "$REPO_ROOT/src/kernel/tls_client.rs"; then
        blocker "outbound TLS client does not verify server certificate chains"
    else
        pass "outbound TLS client certificate-chain blocker not present"
    fi

    rng_src=""
    if [ -f "$REPO_ROOT/src/kernel/rng.rs" ]; then
        rng_src="$REPO_ROOT/src/kernel/rng.rs"
    elif [ -f "$REPO_ROOT/src/kernel/rng/mod.rs" ]; then
        rng_src="$REPO_ROOT/src/kernel/rng/mod.rs"
    fi
    if [ -n "$rng_src" ] \
        && has_literal "pub fn getrandom" "$rng_src" \
        && has_literal "chacha20_block" "$rng_src"; then
        warn "kernel CSPRNG path present in source only (no executed test yet; owner ENT)"
    else
        fail "kernel CSPRNG path is missing"
    fi
}

check_release_artifacts() {
    say "== Release Artifact Discipline =="

    require_file "Cargo.lock"

    local sbom
    sbom="$(ls "$SBOM_DIR"/*/sbom.spdx.json 2>/dev/null | head -n 1)"
    if [ -n "$sbom" ] && python3 -c 'import json, sys; json.load(open(sys.argv[1]))' "$sbom" 2>/dev/null; then
        pass "generated SPDX SBOM present: $sbom"
    else
        blocker "no generated SBOM under $SBOM_DIR/<version>/ (run tools/compliance/generate_sbom.sh; the generator script itself is not evidence)"
    fi

    if find "$REPO_ROOT/docs" -maxdepth 4 -iname '*audit*' | grep -q .; then
        pass "audit-related documentation exists"
    else
        warn "no audit-related documentation found under docs"
    fi
}

check_executed_ci() {
    say "== Executed CI Evidence =="

    if [ ! -f "$EVIDENCE_FILE" ]; then
        blocker "no CI evidence at $EVIDENCE_FILE (merge the evidence-* CI artifacts with tools/ci/record_results.py merge)"
    else
        local named
        named="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1])).get("commit", ""))' "$EVIDENCE_FILE" 2>/dev/null)"
        if [ "$named" != "$EVIDENCE_COMMIT" ]; then
            blocker "CI evidence is for commit ${named:-<none>}, not $EVIDENCE_COMMIT; it vouches for nothing here"
        fi
    fi
    local suite
    for suite in host:cargo-test build:board-orangepi-5b build:orangepi-5b-llm-image build:medical-device \
                 build:agentic-os qemu:test-cli qemu:test-fw qemu:test-sshd qemu:test-ota-delivery \
                 qemu:test-medical-e2e qemu:test-medical-remote qemu:test-net-routing qemu:test-time qemu:test-rng \
                 qemu:test-ssh-identity qemu:test-ssh-rekey qemu:test-signed-config \
                 qemu:test-fault-response qemu:test-fault-seed-gate qemu:test-svc-cli \
                 qemu:test-svc-liveness qemu:test-python-shim-truth; do
        if evidence_suite "$suite"; then
            pass "executed: $suite"
        else
            blocker "no passing CI evidence for $suite"
        fi
    done
}

check_platform_safety() {
    say "== Platform Safety (Blocker 7) =="

    local entry check owner
    for entry in watchdog_reset_recovers:FAULT panic_persists_reason_and_resets:FAULT \
                 reboot_command_resets:FAULT wallclock_set_from_ntp:TIME thermal_trip_throttles:SOAK; do
        check="${entry%%:*}"
        owner="${entry##*:}"
        if python3 - "$BOARD_EVIDENCE_FILE" "$check" <<'PY'
import json
import sys

try:
    doc = json.load(open(sys.argv[1]))
except (OSError, ValueError):
    sys.exit(1)
ok = any(
    e.get("check") == sys.argv[2] and e.get("result") == "pass" and e.get("log")
    for e in doc.get("entries", [])
)
sys.exit(0 if ok else 1)
PY
        then
            pass "board evidence: $check"
        else
            blocker "platform safety: no passing board evidence for $check (owner $owner)"
        fi
    done
}

write_json_report() {
    [ -n "$OUTPUT_FILE" ] || return 0

    mkdir -p "$(dirname "$OUTPUT_FILE")"
    cat > "$OUTPUT_FILE" <<EOF
{
  "timestamp": "$(date -u +%Y-%m-%dT%H:%M:%SZ)",
  "passed": $PASSED,
  "warnings": $WARNINGS,
  "failures": $FAILURES,
  "release_blockers": $BLOCKERS,
  "release_ready": $([ "$FAILURES" -eq 0 ] && [ "$BLOCKERS" -eq 0 ] && echo true || echo false),
  "allow_blockers_mode": $([ "$ALLOW_BLOCKERS" -eq 1 ] && echo true || echo false)
}
EOF
    say "Report written to $OUTPUT_FILE"
}

summarize() {
    say ""
    say "== Production Readiness Summary =="
    say "Passed: $PASSED"
    say "Warnings: $WARNINGS"
    say "Failures: $FAILURES"
    say "Release blockers: $BLOCKERS"

    write_json_report

    if [ "$FAILURES" -ne 0 ]; then
        say "STATUS: FAILED - mechanical checks must be fixed."
        return 1
    fi

    if [ "$BLOCKERS" -ne 0 ]; then
        say "STATUS: BLOCKED - production release gates are not satisfied."
        if [ "$ALLOW_BLOCKERS" -eq 1 ]; then
            say "ALLOW-BLOCKERS mode enabled; returning success for visibility only."
            return 0
        fi
        return 1
    fi

    say "STATUS: RELEASE GATE PASSED"
    return 0
}

while [ $# -gt 0 ]; do
    case "$1" in
        --run-build)
            RUN_BUILD=1
            shift
            ;;
        --allow-blockers)
            ALLOW_BLOCKERS=1
            shift
            ;;
        --output=*)
            OUTPUT_FILE="${1#*=}"
            shift
            ;;
        --evidence=*)
            EVIDENCE_FILE="${1#*=}"
            shift
            ;;
        --board-evidence=*)
            BOARD_EVIDENCE_FILE="${1#*=}"
            shift
            ;;
        --device-env=*)
            # Factory env file (deploy/production/device.env.example):
            # NEXUSAI_* overrides exactly as the per-device build sees them.
            set -a
            # shellcheck disable=SC1090
            . "${1#*=}"
            set +a
            shift
            ;;
        --sbom-dir=*)
            SBOM_DIR="${1#*=}"
            shift
            ;;
        --evidence-commit=*)
            EVIDENCE_COMMIT="${1#*=}"
            shift
            ;;
        --verbose)
            VERBOSE=1
            shift
            ;;
        --help)
            usage
            exit 0
            ;;
        *)
            say "Unknown option: $1"
            usage
            exit 1
            ;;
    esac
done

if [ -z "$EVIDENCE_COMMIT" ]; then
    EVIDENCE_COMMIT="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
    if [ -n "$(git -C "$REPO_ROOT" status --porcelain --untracked-files=no 2>/dev/null)" ]; then
        # Evidence for HEAD cannot vouch for uncommitted edits.
        EVIDENCE_COMMIT="$EVIDENCE_COMMIT+dirty"
    fi
fi

say "NexusAI OS Production Readiness Validator"
say "Repository: $REPO_ROOT"
say ""

check_toolchain
check_build
check_release_docs
check_configuration
check_kernel_hardening
check_security_sources
check_release_artifacts
check_executed_ci
check_platform_safety
summarize
exit $?
