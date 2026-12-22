#!/usr/bin/env bash
# Hardened OpenBao test stack (production gate "OpenBao hardening", UCF
# CR-008).  Frameworks: SOC 2 CC6.1/CC6.6/CC6.7, ISO 27001 A.5.17/A.8.24.
#
# Proves, against a NON-dev OpenBao 2.4.0 (raft, TLS 1.3 with a throwaway CA,
# audit device on, root token revoked before certsvc runs):
#   - certsvc authenticates with AppRole (token_ttl=60s, token_max_ttl=5m)
#     bound to deploy/openbao/certsvc-policy.hcl ONLY (no default policy);
#   - `certsvc openbao-provision` creates the signer objects with the
#     privileged token, and serving only verifies them;
#   - `certsvc issuer register` records an issuer created with `bao`, audited
#     on the tenant and the system chain;
#   - issue, renew, revoke and bundle signing work across a token expiry, on
#     the shared CA and on a nested sub-CA mount pki-tenant/<tenant>;
#   - the token is renewed against the real server (a successful
#     auth/token/renew-self in the audit log, not only re-logins);
#   - the serving token gets 403 on sys/, transit export and key config,
#     other mounts, policy writes, transit encrypt, KV writes and the sub-CA
#     mount's roles/config (exactly 13 denials, counted);
#   - plain http, a server certificate from another CA, a static token and
#     the enforcement switch outside CERTSVC_ENV=test are refused.
# Project certsvc-hardened-test only (ports 25470 / 28230 / 28110, override
# with CERTSVC_HARDENED_{POSTGRES,OPENBAO,HTTP}_PORT; below 32768 because Linux
# hands 32768-60999 to outgoing connections, and one held 58230 when this stack
# started: "address already in use", CI 2026-12-22), torn down with its
# volumes on every exit.  At the end the OpenBao audit log must have recorded
# the AppRole logins (the device is declared in deploy/openbao/openbao.hcl).
#
# TEST ONLY: one unseal key share (-key-shares=1 -key-threshold=1), the init
# output and the AppRole secret id live in a mktemp directory that the exit
# trap deletes; secrets reach `bao` through `docker compose exec -e NAME`
# (value from this script's environment, not the command line).  The TLS key
# and the secret-id file are made world-readable INSIDE that temp directory
# so the containers' unprivileged users can read the bind mounts.
# Production seal / auto-unseal, HA and backups: operations runbook, UCF
# KEY-002.
set -euo pipefail
cd "$(dirname "$0")/.."

# Keep a Mac awake until this script ends: the token renewal check fails when
# the computer sleeps past the 60 s token TTL (2026-12-21).  -s only works on
# mains power, and closing the lid can still force a sleep; tests/hardened.rs
# then says that the computer slept.
if [ "$(uname -s)" = Darwin ] && command -v caffeinate >/dev/null; then
  caffeinate -is -w $$ >/dev/null 2>&1 &
fi

host_target=$(rustc -vV | sed -n 's/^host: //p')
# Where the Compose ports are reached from (127.0.0.1 of the Docker host;
# scripts/ci-local.sh sets host.docker.internal, which the test PKI names).
test_host=${CERTSVC_TEST_HOST:-127.0.0.1}
export CERTSVC_HARDENED_POSTGRES_PORT=${CERTSVC_HARDENED_POSTGRES_PORT:-25470}
export CERTSVC_HARDENED_OPENBAO_PORT=${CERTSVC_HARDENED_OPENBAO_PORT:-28230}
export CERTSVC_HARDENED_HTTP_PORT=${CERTSVC_HARDENED_HTTP_PORT:-28110}

work=$(mktemp -d "${TMPDIR:-/tmp}/certsvc-hardened.XXXXXX")
tls="$work/tls"
approle="$work/approle"
secrets="$work/secrets"
mkdir -p "$tls" "$approle" "$secrets"
chmod 700 "$secrets"
export CERTSVC_HARDENED_TLS_DIR="$tls"
export CERTSVC_HARDENED_APPROLE_DIR="$approle"
export CERTSVC_HARDENED_ROLE_ID=""

compose() {
  docker compose -f docker-compose.hardened.yml -p certsvc-hardened-test "$@"
}
cleanup() {
  compose down -v --remove-orphans >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT INT TERM
compose down -v --remove-orphans >/dev/null 2>&1 || true

fail() {
  echo "test-hardened: FAIL $*" >&2
  exit 1
}
# init.json field: `json_field <file> <key> [index]`.
json_field() {
  python3 -c 'import json, sys
value = json.load(open(sys.argv[1]))[sys.argv[2]]
print(value[int(sys.argv[3])] if len(sys.argv) > 3 else value)' "$@"
}

# --- 1. Throwaway TLS PKI (rcgen, no OpenSSL) --------------------------------
cargo run --locked --quiet --target "$host_target" --example gen_test_pki -- "$tls"
chmod 755 "$work" "$tls" "$approle"
chmod 644 "$tls"/*.pem

# --- 2. PostgreSQL and a sealed OpenBao ---------------------------------------
compose build --quiet migrate certsvc
compose up -d --wait postgres
compose up -d openbao
status=1
for _ in $(seq 1 60); do
  status=0
  compose exec -T openbao bao status >/dev/null 2>&1 || status=$?
  [ "$status" -eq 2 ] && break
  sleep 1
done
[ "$status" -eq 2 ] || fail "OpenBao did not come up sealed (bao status exit $status)"

# --- 3. Init (TEST ONLY: one share), unseal ------------------------------------
compose exec -T openbao bao operator init -key-shares=1 -key-threshold=1 -format=json \
  >"$secrets/init.json"
UNSEAL_KEY=$(json_field "$secrets/init.json" unseal_keys_b64 0)
BAO_TOKEN=$(json_field "$secrets/init.json" root_token)
export UNSEAL_KEY BAO_TOKEN
compose exec -T -e UNSEAL_KEY openbao sh -c 'bao operator unseal "$UNSEAL_KEY" >/dev/null'
unset UNSEAL_KEY
rootbao() { compose exec -T -e BAO_TOKEN openbao bao "$@"; }
ready=0
for _ in $(seq 1 60); do
  if rootbao token lookup >/dev/null 2>&1; then ready=1; break; fi
  sleep 1
done
[ "$ready" -eq 1 ] || fail "OpenBao did not become active after unseal"

# --- 4. Audit device check, PKI, AppRole, policy -------------------------------
# The audit device is declared in deploy/openbao/openbao.hcl (OpenBao 2.4
# refuses `bao audit enable` over the API); prove it is active.
rootbao audit list | grep -q '^certsvc-audit/ *file' || fail "audit device not active"
rootbao secrets enable -path=pki-shared -max-lease-ttl=87600h pki >/dev/null
rootbao auth enable approle >/dev/null
rootbao policy write certsvc - <deploy/openbao/certsvc-policy.hcl >/dev/null
rootbao write auth/approle/role/certsvc \
  token_policies=certsvc token_no_default_policy=true \
  token_ttl=60s token_max_ttl=5m secret_id_num_uses=0 >/dev/null
CERTSVC_HARDENED_ROLE_ID=$(rootbao read -field=role_id auth/approle/role/certsvc/role-id)
export CERTSVC_HARDENED_ROLE_ID
rootbao write -f -field=secret_id auth/approle/role/certsvc/secret-id >"$approle/secret-id"
chmod 644 "$approle/secret-id"

# The tenant's issuer, created by the administrator with `bao` (certsvc
# creates nothing in OpenBao outside dev): shared CA + the three roles with
# the same constraints as openbao::configure_role.
tenant=$(python3 -c 'import uuid; print(uuid.uuid4())')
simple=${tenant//-/}
rootbao write -field=certificate pki-shared/root/generate/internal \
  common_name="certsvc hardened test-only shared CA" ttl=87600h \
  key_type=ec key_bits=256 exclude_cn_from_sans=true >/dev/null
# The tenant's sub-CA on the NESTED mount pki-tenant/<tenant> (review fix
# round 1: OpenBao's ACL `+` matches whole segments only), an intermediate
# signed by the shared CA.
sub_mount="pki-tenant/$simple"
rootbao secrets enable -path="$sub_mount" -max-lease-ttl=43800h pki >/dev/null
sub_csr=$(rootbao write -field=csr "$sub_mount/intermediate/generate/internal" \
  common_name="certsvc hardened test-only tenant sub-CA" key_type=ec key_bits=256)
sub_cert=$(rootbao write -field=certificate pki-shared/root/sign-intermediate \
  csr="$sub_csr" common_name="certsvc hardened test-only tenant sub-CA" ttl=43800h)
rootbao write "$sub_mount/intermediate/set-signed" certificate="$sub_cert" >/dev/null
for role in "pki-shared/roles/t${simple}" "$sub_mount/roles/t${simple}"; do
for kind in board workstation recovery; do
  rootbao write "${role}-${kind}" \
    allow_any_name=true enforce_hostnames=false allow_ip_sans=false \
    allow_localhost=false allow_bare_domains=false \
    allow_subdomains=false allow_glob_domains=false \
    allow_wildcard_certificates=false use_csr_common_name=false use_csr_sans=false \
    require_cn=true organization="$tenant" ou="$kind" \
    max_ttl=87600h key_type=any key_bits=0 signature_bits=256 \
    client_flag=true server_flag=false no_store=false >/dev/null
done
done

# --- 5. Provision the signer with the root token, then revoke it ---------------
export CERTSVC_OPENBAO_PROVISION_TOKEN="$BAO_TOKEN"
provision=$(compose run --rm --no-deps -T -e CERTSVC_OPENBAO_PROVISION_TOKEN certsvc \
  openbao-provision 2>&1) || fail "openbao-provision: $provision"
unset CERTSVC_OPENBAO_PROVISION_TOKEN
printf '%s\n' "$provision" | grep -q '^openbao-provision: ' || fail "openbao-provision: $provision"
# Idempotent: a second run keeps everything (needs the token again, so it
# runs before the revocation).
export CERTSVC_OPENBAO_PROVISION_TOKEN="$BAO_TOKEN"
compose run --rm --no-deps -T -e CERTSVC_OPENBAO_PROVISION_TOKEN certsvc openbao-provision \
  >/dev/null 2>&1 || fail "openbao-provision is not idempotent"
unset CERTSVC_OPENBAO_PROVISION_TOKEN
rootbao token revoke -self >/dev/null
if rootbao token lookup >/dev/null 2>&1; then fail "the root token survived its revocation"; fi
unset BAO_TOKEN
rm -f "$secrets/init.json"

# --- 6. Schema, tenant, audited issuer registration (AppRole) -------------------
compose run --rm migrate >/dev/null 2>&1 || fail "migrate"
compose exec -T postgres psql -U certsvc -d certsvc -v ON_ERROR_STOP=1 -q -c \
  "INSERT INTO tenants (id, slug, display_name) VALUES ('$tenant', 'hardened-$simple', 'Hardened Test Hospital'); INSERT INTO policies (tenant_id) VALUES ('$tenant');" \
  >/dev/null
register=$(compose run --rm --no-deps -T certsvc issuer register "$tenant" shared 2>&1) \
  || fail "issuer register: $register"
printf '%s\n' "$register" | grep -q "mount pki-shared replaced=false" \
  || fail "issuer register: $register"
register=$(compose run --rm --no-deps -T certsvc issuer register "$tenant" sub-ca 2>&1) \
  || fail "issuer register sub-ca: $register"
printf '%s\n' "$register" | grep -qF "mount $sub_mount replaced=false" \
  || fail "issuer register sub-ca: $register"
audited=$(compose exec -T postgres psql -U certsvc -d certsvc -Atc \
  "SELECT count(*) FROM audit WHERE tenant_id = '$tenant' AND action = 'issuer_registered' AND actor = 'cli'")
[ "$audited" = "2" ] || fail "issuer_registered audit rows: $audited"
# ...and the same row on the system chain (nil tenant), naming the tenant.
system_audited=$(compose exec -T postgres psql -U certsvc -d certsvc -Atc \
  "SELECT count(*) FROM audit WHERE tenant_id = '00000000-0000-0000-0000-000000000000' AND action = 'issuer_registered' AND actor = 'cli' AND details->>'tenant_id' = '$tenant'")
[ "$system_audited" = "2" ] || fail "issuer_registered system-chain rows: $system_audited"

# --- 7. Start-up refusals of the serving image ---------------------------------
refused() {
  local expect=$1
  shift
  local output status=0
  output=$(compose run --rm --no-deps -T "$@" certsvc 2>&1) || status=$?
  [ "$status" -ne 0 ] || fail "not refused ($expect): $output"
  printf '%s\n' "$output" | grep -qF "$expect" || fail "wrong refusal (want $expect): $output"
  echo "test-hardened: refused ok: $expect"
}
refused "CERTSVC_OPENBAO_TOKEN is refused" \
  -e CERTSVC_OPENBAO_ROLE_ID= -e CERTSVC_OPENBAO_SECRET_ID_FILE= \
  -e CERTSVC_OPENBAO_TOKEN=certsvc-static-test-only
refused "CERTSVC_OPENBAO_ADDR must be an https:// address" \
  -e CERTSVC_OPENBAO_ADDR=http://openbao:8200
refused "CERTSVC_ENFORCE_PROD_CHECKS must be unset outside CERTSVC_ENV=test" \
  -e CERTSVC_ENV=dev

# --- 8. Serve with AppRole -------------------------------------------------------
compose up -d certsvc
ready=0
for _ in $(seq 1 60); do
  if curl -fsS "http://${test_host}:$CERTSVC_HARDENED_HTTP_PORT/healthz" >/dev/null 2>&1; then
    ready=1
    break
  fi
  sleep 1
done
[ "$ready" -eq 1 ] || { compose logs certsvc >&2; fail "certsvc did not serve"; }
curl -fsS "http://${test_host}:$CERTSVC_HARDENED_HTTP_PORT/healthz" | grep -Fxq '{"status":"ok"}' \
  || fail "healthz"

# --- 9. Host tests over TLS with the AppRole -------------------------------------
CERTSVC_TEST_DATABASE_URL="postgres://certsvc:certsvc-hardened-test-only@${test_host}:$CERTSVC_HARDENED_POSTGRES_PORT/certsvc" \
CERTSVC_TEST_SERVE_PASSWORD=certsvc-serve-hardened-test-only \
CERTSVC_HARDENED_OPENBAO_ADDR="https://${test_host}:$CERTSVC_HARDENED_OPENBAO_PORT" \
CERTSVC_HARDENED_OPENBAO_CA_FILE="$tls/ca.pem" \
CERTSVC_HARDENED_SECRET_ID_FILE="$approle/secret-id" \
CERTSVC_HARDENED_TENANT="$tenant" \
  cargo test --locked --target "$host_target" --test hardened -- \
  --ignored --test-threads=1 --nocapture 2>&1 | tee "$work/tests.log"
grep -q '^test result: ok. 3 passed' "$work/tests.log" || fail "hardened tests"
# Exactly the expected denials (tests/hardened.rs `denied`): 11 original + 2
# on the nested sub-CA mount (roles, config/urls).
expected_negatives=13
negatives=$(grep -c 'hardened: negative .* -> 403$' "$work/tests.log" || true)
[ "$negatives" = "$expected_negatives" ] \
  || fail "403 negatives: $negatives, expected $expected_negatives"
grep -qF "hardened: sub-CA issue and revoke ok on $sub_mount" "$work/tests.log" \
  || fail "the sub-CA leg did not run"

# Nothing secret in the service logs (the role id is the only identifier the
# containers were given; the secret id comes from the file).
logs=$(compose logs --no-color certsvc 2>&1)
if printf '%s\n' "$logs" | grep -qF "$CERTSVC_HARDENED_ROLE_ID" \
  || printf '%s\n' "$logs" | grep -qF "$(cat "$approle/secret-id")"; then
  fail "an AppRole credential appears in the certsvc log"
fi

compose exec -T openbao cat /openbao/logs/audit.log >"$work/audit.log"
# Successful responses per path in the OpenBao audit log (JSON lines).
audit_ok() {
  python3 -c 'import json, sys
count = 0
for line in open(sys.argv[1]):
    try:
        entry = json.loads(line)
    except ValueError:
        continue
    if (entry.get("type") == "response"
            and entry.get("request", {}).get("path") == sys.argv[2]
            and not entry.get("error")):
        count += 1
print(count)' "$work/audit.log" "$1"
}
audit_logins=$(audit_ok auth/approle/login)
[ "${audit_logins:-0}" -gt 0 ] || fail "the OpenBao audit device recorded no AppRole login"
# Review fix round 1: the ~46 s request in the host test renewed against the
# REAL server; a wrong renew-self grant would only show as a re-login.
audit_renewals=$(audit_ok auth/token/renew-self)
[ "${audit_renewals:-0}" -ge 1 ] || fail "no successful auth/token/renew-self in the OpenBao audit log"

echo "test-hardened: PASS tenant=$tenant negatives_403=$negatives audit_logins=$audit_logins audit_renewals=$audit_renewals"
