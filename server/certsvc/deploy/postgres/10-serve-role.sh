#!/usr/bin/env bash
# Serving login of the Compose stacks (production gate "serving login";
# SOC 2 CC6.1/CC6.3 least privilege, ISO 27001 A.8.2, HIPAA 164.312(b)).
#
# Creates, when absent:
#   certsvc_app    NOLOGIN, the role every migration grants to (also created
#                  by migration 0005; created here first so the login can
#                  join it before the first migration has run);
#   certsvc_serve  LOGIN, member of certsvc_app, password $CERTSVC_SERVE_PASSWORD.
# certsvc serves as certsvc_serve; only `certsvc migrate` uses the owner.
#
# Runs twice in Compose, both idempotent:
#   - as a postgres init script (/docker-entrypoint-initdb.d), on a fresh
#     volume only, over the local socket;
#   - as the one-shot `serve-role` service on every `up` (PGHOST/PGUSER/
#     PGPASSWORD set), so an existing dev volume made before this script
#     gains the role too.
# An existing role keeps its password and attributes; its membership in
# certsvc_app is re-asserted.  No secret is printed.
set -euo pipefail

: "${CERTSVC_SERVE_PASSWORD:?CERTSVC_SERVE_PASSWORD is required}"
user="${PGUSER:-${POSTGRES_USER:-certsvc}}"
database="${PGDATABASE:-${POSTGRES_DB:-certsvc}}"

psql -v ON_ERROR_STOP=1 -X -q --username "$user" --dbname "$database" \
    -v serve_password="$CERTSVC_SERVE_PASSWORD" <<'SQL'
\o /dev/null
SET client_min_messages = warning;
-- Same key as tests/common/mod.rs (ROLE_LOCK_KEY), in the same maintenance
-- database: serialises with the harnesses of parallel test binaries.
SELECT pg_advisory_lock(7162256626881553153);
SELECT 'CREATE ROLE certsvc_app NOLOGIN'
WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'certsvc_app')
\gexec
SELECT format('CREATE ROLE certsvc_serve LOGIN PASSWORD %L IN ROLE certsvc_app',
              :'serve_password')
WHERE NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'certsvc_serve')
\gexec
GRANT certsvc_app TO certsvc_serve;
SELECT pg_advisory_unlock(7162256626881553153);
SQL
echo "serve-role: certsvc_serve ready"
