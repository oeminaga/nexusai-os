-- Production gate "OpenBao hardening", review fix round 1 (UCF CR-008; SOC 2
-- CC6.1 least privilege).  2026-11-27.
--
-- Per-tenant sub-CA mounts become NESTED: `pki-tenant/<tenant uuid, simple
-- form>`.  OpenBao's ACL `+` matches a whole path segment only, so the flat
-- `pki-tenant-<uuid>` mount could not be covered by the static serving
-- policy (`pki-tenant-+/...` matched nothing; proven on OpenBao 2.4.0).
-- The CHECK admits exactly that one shape with a slash; every other mount
-- stays a plain identifier.  Nothing is deployed yet, so no rows move.
ALTER TABLE issuing_cas DROP CONSTRAINT issuing_cas_mount_check;
ALTER TABLE issuing_cas ADD CONSTRAINT issuing_cas_mount_check CHECK (
    mount ~ '^[a-z0-9][a-z0-9-]{0,62}$'
    OR mount ~ '^pki-tenant/[0-9a-f]{32}$'
);
