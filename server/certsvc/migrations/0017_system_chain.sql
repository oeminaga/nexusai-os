-- Production gate I6, part 1: the reserved system audit chain (SOC 2 CC6.1 /
-- CC6.2 / CC6.3, ISO 27001 A.5.16 / A.5.18, HIPAA 164.308(a)(3)(ii)(C),
-- 164.308(a)(4); design ruling 7).  2026-11-27.
--
-- The audit chain is per tenant (0005) and audit.tenant_id references
-- tenants, but operator and console actions (creating operators, inviting
-- the first admin of a hospital) belong to no hospital.  They go on the
-- chain of a real tenants row with the nil UUID and is_system = true, so
-- they are hash-chained, verified and exported exactly like the rest
-- (audit::SYSTEM_TENANT).
--
-- The row is invisible: tenants_visible is the ONLY relation tenant-
-- iterating code reads (tenant list, scheduler, policy sweeps), and the
-- system row can own no hospital data (CHECKs below) and cannot be changed
-- or deleted (trigger).  Operator accounts keep tenant_id NULL (0001).
ALTER TABLE tenants
    ADD COLUMN is_system boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT tenants_system_is_nil_check CHECK (
        is_system = (id = '00000000-0000-0000-0000-000000000000'::uuid)
    );

INSERT INTO tenants (id, slug, display_name, plan, is_system)
VALUES ('00000000-0000-0000-0000-000000000000', 'system', 'System', 'system', true);

CREATE FUNCTION guard_system_tenant() RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'the system tenant row cannot be changed or deleted'
        USING ERRCODE = 'check_violation';
END;
$$;

REVOKE ALL ON FUNCTION guard_system_tenant() FROM PUBLIC;

CREATE TRIGGER tenants_guard_system
BEFORE UPDATE OR DELETE ON tenants
FOR EACH ROW WHEN (OLD.is_system)
EXECUTE FUNCTION guard_system_tenant();

-- security_invoker: read with the caller's privileges (SELECT on tenants),
-- never the owner's.
CREATE VIEW tenants_visible WITH (security_invoker = true) AS
    SELECT id, slug, display_name, plan, created_at, updated_at
    FROM tenants
    WHERE NOT is_system;

GRANT SELECT ON tenants_visible TO certsvc_app;

-- Hospital data never sits on the system tenant.  Hospital users are
-- covered by users_not_system_tenant (operators have tenant_id NULL, which
-- a CHECK lets through); sessions, board check-ins and renewal reminders
-- reference users, boards and certificates by (tenant_id, id).
ALTER TABLE users ADD CONSTRAINT users_not_system_tenant
    CHECK (tenant_id <> '00000000-0000-0000-0000-000000000000'::uuid);
ALTER TABLE policies ADD CONSTRAINT policies_not_system_tenant
    CHECK (tenant_id <> '00000000-0000-0000-0000-000000000000'::uuid);
ALTER TABLE boards ADD CONSTRAINT boards_not_system_tenant
    CHECK (tenant_id <> '00000000-0000-0000-0000-000000000000'::uuid);
ALTER TABLE certificates ADD CONSTRAINT certificates_not_system_tenant
    CHECK (tenant_id <> '00000000-0000-0000-0000-000000000000'::uuid);
ALTER TABLE requests ADD CONSTRAINT requests_not_system_tenant
    CHECK (tenant_id <> '00000000-0000-0000-0000-000000000000'::uuid);
ALTER TABLE policy_requests ADD CONSTRAINT policy_requests_not_system_tenant
    CHECK (tenant_id <> '00000000-0000-0000-0000-000000000000'::uuid);
ALTER TABLE issuing_cas ADD CONSTRAINT issuing_cas_not_system_tenant
    CHECK (tenant_id <> '00000000-0000-0000-0000-000000000000'::uuid);
ALTER TABLE bundles ADD CONSTRAINT bundles_not_system_tenant
    CHECK (tenant_id <> '00000000-0000-0000-0000-000000000000'::uuid);
ALTER TABLE bundle_groups ADD CONSTRAINT bundle_groups_not_system_tenant
    CHECK (tenant_id <> '00000000-0000-0000-0000-000000000000'::uuid);
ALTER TABLE revoked_keys ADD CONSTRAINT revoked_keys_not_system_tenant
    CHECK (tenant_id <> '00000000-0000-0000-0000-000000000000'::uuid);
