-- Production gate "serving login" (SOC 2 CC6.1/CC6.3 least privilege,
-- ISO 27001 A.8.2 privileged access / A.8.15 protection of logs, HIPAA
-- 164.312(b) audit controls).
--
-- certsvc now serves as a login role that is a member of certsvc_app
-- (Compose: certsvc_serve, deploy/postgres/10-serve-role.sh) and migrates as
-- the owner in a separate step (`certsvc migrate`).  This migration closes
-- the remaining ways the application role could gain more than the grants
-- each migration states explicitly (design ruling 5: no blanket default
-- grant; tests/privilege.rs EXPECTED lists every table's grant and fails on
-- a table it does not know).
--
-- The login role itself is NOT created here: it carries a password, a
-- cluster credential that belongs to the deployment, not to the schema
-- (README "Database roles").

-- Default privileges of objects the migrating owner creates later.  The
-- global PostgreSQL defaults grant nothing on tables or sequences to
-- PUBLIC or certsvc_app; these per-schema entries hold that line should
-- somebody add a per-schema default grant (per-schema defaults can only
-- ADD to the global ones, so they cannot remove the global PUBLIC EXECUTE
-- on functions: every function the application may call is granted or
-- revoked explicitly, as 0005 does for audit_chain_append).
ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM PUBLIC;
ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON TABLES FROM certsvc_app;
ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM PUBLIC;
ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON SEQUENCES FROM certsvc_app;
ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON FUNCTIONS FROM PUBLIC;
ALTER DEFAULT PRIVILEGES IN SCHEMA public REVOKE ALL ON FUNCTIONS FROM certsvc_app;

-- The serving role creates nothing: a table of its own would be owned by it
-- (and outside every grant review).  PostgreSQL 15+ no longer grants CREATE
-- on public to PUBLIC; an upgraded or hand-made cluster may still.
REVOKE CREATE ON SCHEMA public FROM PUBLIC, certsvc_app;

-- TRIGGER would let certsvc_app attach triggers to a table (CREATE TRIGGER
-- needs only that privilege plus EXECUTE on an existing function), and
-- REFERENCES lets it point foreign keys at a table.  0005's grants never
-- included either; this states it for every table, and the privilege
-- self-check (src/privilege.rs) refuses TRIGGER on audit/audit_heads.
REVOKE TRIGGER, REFERENCES ON ALL TABLES IN SCHEMA public FROM certsvc_app;
