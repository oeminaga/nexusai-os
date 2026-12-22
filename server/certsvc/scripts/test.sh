#!/usr/bin/env bash
# certsvc integration matrix against a disposable Compose stack (the root
# `make test-certsvc` with the serving-login checks added; CI job `certsvc`).
# Frameworks: SOC2 CC6.1/CC6.3/CC7.2/CC8.1, ISO 27001 A.8.2 + A.8.15 + A.8.29,
# HIPAA 164.312(b).
#
# Beyond the test crates and /healthz it proves the production gate "serving
# login" on the running stack:
#   - the certsvc container's database sessions belong to certsvc_serve,
#     although the caller exports the OWNER URL as CERTSVC_DATABASE_URL (as
#     the root Makefile does): Compose must not pass it on;
#   - the container's startup self-check printed no privilege warning and
#     certsvc_serve has no CREATE on schema public;
#   - the same image under CERTSVC_ENV=prod with the owner URL refuses to
#     start ("over-privileged");
#   - SIGTERM drains and exits 0 with `event=shutdown_complete abandoned=0`
#     (graceful shutdown, CR-008).
# Project certsvc-test only (ports 25442 / 28202 / 28082 / 28452, below Linux's
# outgoing-connection range 32768-60999, see test-hardened.sh), torn down with its
# volumes on every exit.  Every credential here is test-only.
set -euo pipefail
cd "$(dirname "$0")/.."

host_target=$(rustc -vV | sed -n 's/^host: //p')
# Where the Compose ports are reached from (they bind 127.0.0.1 of the
# Docker host).  scripts/ci-local.sh runs this script inside a container and
# sets host.docker.internal.
test_host=${CERTSVC_TEST_HOST:-127.0.0.1}
postgres_port=${CERTSVC_TEST_POSTGRES_PORT:-25442}
openbao_port=${CERTSVC_TEST_OPENBAO_PORT:-28202}
http_port=${CERTSVC_TEST_HTTP_PORT:-28082}
# Not the dev default 58443: a dev or sibling stack holding it made `up` fail.
board_port=${CERTSVC_TEST_BOARD_HTTPS_PORT:-28452}

export CERTSVC_POSTGRES_PASSWORD=certsvc-test-only
export CERTSVC_SERVE_PASSWORD=certsvc-serve-test-only
# The owner URL under the serving name, exactly as the root Makefile exports it.
export CERTSVC_DATABASE_URL=postgres://certsvc:certsvc-test-only@postgres:5432/certsvc
export CERTSVC_OPENBAO_ADDR=http://openbao:8200
export CERTSVC_OPENBAO_TOKEN=certsvc-test-root-token
export CERTSVC_ENV=test
export CERTSVC_BUNDLE_SIGNER=openbao
export CERTSVC_POSTGRES_PORT=$postgres_port
export CERTSVC_OPENBAO_PORT=$openbao_port
export CERTSVC_HTTP_PORT=$http_port
export CERTSVC_BOARD_HTTPS_PORT=$board_port

compose() {
  docker compose --env-file .env.example -f docker-compose.yml -p "${CERTSVC_TEST_PROJECT:-certsvc-test}" "$@"
}
cleanup() { compose down -v --remove-orphans >/dev/null 2>&1 || true; }
trap cleanup EXIT INT TERM
cleanup

compose up -d --build

CERTSVC_TEST_DATABASE_URL=postgres://certsvc:certsvc-test-only@${test_host}:$postgres_port/certsvc \
CERTSVC_TEST_SERVE_PASSWORD=$CERTSVC_SERVE_PASSWORD \
CERTSVC_TEST_OPENBAO_ADDR=http://${test_host}:$openbao_port \
CERTSVC_TEST_OPENBAO_TOKEN=$CERTSVC_OPENBAO_TOKEN \
  cargo test --locked --target "$host_target"

ready=0
for _ in $(seq 1 60); do
  if curl -fsS "http://${test_host}:$http_port/healthz" >/dev/null 2>&1; then ready=1; break; fi
  sleep 1
done
if [ "$ready" -ne 1 ]; then compose logs; exit 1; fi
curl -fsS "http://${test_host}:$http_port/healthz" | grep -Fx '{"status":"ok"}'

# Every session the service holds (db::APPLICATION_NAME) is certsvc_serve.
logins=$(compose exec -T postgres psql -U certsvc -d certsvc -Atc \
  "select coalesce(string_agg(distinct usename::text, ','), '') from pg_stat_activity where application_name = 'certsvc'")
if [ "$logins" != "certsvc_serve" ]; then
  echo "test-certsvc: FAIL serving login is '${logins}', expected certsvc_serve" >&2
  exit 1
fi

# The serving container's own startup self-check (src/privilege.rs) found
# nothing: under CERTSVC_ENV=test a violation is only a warning line.
if compose logs --no-color certsvc 2>&1 | grep -q 'event=serving_privilege_warning'; then
  echo "test-certsvc: FAIL the serving login has privilege violations" >&2
  compose logs --no-color certsvc 2>&1 | grep 'event=serving_privilege_warning' >&2
  exit 1
fi
schema_create=$(compose exec -T postgres psql -U certsvc -d certsvc -Atc \
  "select has_schema_privilege('certsvc_serve', 'public', 'CREATE')")
if [ "$schema_create" != "f" ]; then
  echo "test-certsvc: FAIL certsvc_serve has CREATE on schema public" >&2
  exit 1
fi

# The prod serve path refuses the owner login.
set +e
refusal=$(compose run --rm --no-deps -T \
  -e CERTSVC_ENV=prod \
  -e CERTSVC_DATABASE_URL=postgres://certsvc:certsvc-test-only@postgres:5432/certsvc \
  certsvc 2>&1)
status=$?
set -e
if [ "$status" -eq 0 ] || ! printf '%s\n' "$refusal" | grep -q 'over-privileged'; then
  echo "test-certsvc: FAIL prod with the owner login was not refused (exit $status)" >&2
  printf '%s\n' "$refusal" >&2
  exit 1
fi

# Graceful shutdown (CR-008): SIGTERM drains and exits 0 with nothing
# abandoned (the stack is idle here; tests/shutdown.rs covers the drain with
# work in flight).
compose kill -s TERM certsvc >/dev/null
container=$(compose ps -a -q certsvc)
exit_code=""
for _ in $(seq 1 60); do
  if [ "$(docker inspect -f '{{.State.Running}}' "$container")" = "false" ]; then
    exit_code=$(docker inspect -f '{{.State.ExitCode}}' "$container")
    break
  fi
  sleep 1
done
if [ "$exit_code" != "0" ] \
  || ! compose logs --no-color certsvc 2>&1 | grep -q 'event=shutdown_complete abandoned=0'; then
  echo "test-certsvc: FAIL SIGTERM did not drain cleanly (exit '${exit_code}')" >&2
  compose logs --no-color certsvc 2>&1 | tail -20 >&2
  exit 1
fi

echo "test-certsvc: PASS serving_login=$logins shutdown=clean"
