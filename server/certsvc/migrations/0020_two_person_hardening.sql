-- Production gate I6, part 2, review fix round 1: two-person control that
-- one person cannot get around (SOC 2 CC6.1 / CC6.2 / CC6.3, ISO 27001
-- A.5.3 segregation of duties / A.5.16 / A.5.18, HIPAA
-- 164.308(a)(3)(ii)(C), 164.308(a)(4)).  2026-11-27.
--
-- 1. users.enrolled_invite_id: the invite the account's CURRENT credentials
--    were enrolled with (users::accept_invite sets it).  Its created_by is
--    who held the enrolment token: they could have chosen the password and
--    TOTP secret themselves.  users::inviter_related refuses that person as
--    the account's second person, and the account as theirs, in every
--    two-person approval (account changes, certificate requests, policy
--    changes).  NULL (accounts enrolled before this migration, console
--    invites have created_by NULL anyway) never matches.  user_invites rows
--    are never deleted (0016), so the reference always resolves.
ALTER TABLE users ADD COLUMN enrolled_invite_id uuid REFERENCES user_invites(id);

-- 2. The last-admin / last-operator triggers of 0019 counted active rows
--    under a FOR UPDATE on the tenant row.  That serialises READ COMMITTED
--    writers only: under REPEATABLE READ or SERIALIZABLE the second
--    transaction keeps the snapshot it took before the first committed, so
--    it still counts the other admin as active, and a row that was only
--    locked (never updated) raises no serialization failure.  0019's
--    "for any writer" was therefore wrong.  A write that would take away an
--    active admin or operator is now REFUSED outside READ COMMITTED (the
--    service runs READ COMMITTED throughout; a real write to the tenant row
--    instead would hit tenants_guard_system on the system row).  Moving an
--    admin to another tenant (UPDATE OF tenant_id) takes it away too.
CREATE OR REPLACE FUNCTION users_keep_one_admin() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' OR NOT (NEW.role = 'hospital_admin'
                                AND NEW.state IN ('active', 'invited')
                                AND NEW.tenant_id IS NOT DISTINCT FROM OLD.tenant_id) THEN
        IF current_setting('transaction_isolation') <> 'read committed' THEN
            RAISE EXCEPTION 'taking away an active admin needs READ COMMITTED'
                USING ERRCODE = 'serialization_failure';
        END IF;
        PERFORM 1 FROM tenants WHERE id = OLD.tenant_id FOR UPDATE;
        IF NOT EXISTS (SELECT 1 FROM users
                       WHERE tenant_id = OLD.tenant_id AND role = 'hospital_admin'
                         AND state = 'active') THEN
            RAISE EXCEPTION 'tenant % would have no active admin', OLD.tenant_id
                USING ERRCODE = 'check_violation', CONSTRAINT = 'users_keep_one_admin';
        END IF;
    END IF;
    RETURN NULL;
END;
$$;

CREATE OR REPLACE FUNCTION users_keep_one_operator() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' OR NOT (NEW.role = 'operator'
                                AND NEW.state IN ('active', 'invited')
                                AND NEW.tenant_id IS NULL) THEN
        IF current_setting('transaction_isolation') <> 'read committed' THEN
            RAISE EXCEPTION 'taking away an active operator needs READ COMMITTED'
                USING ERRCODE = 'serialization_failure';
        END IF;
        PERFORM 1 FROM tenants
            WHERE id = '00000000-0000-0000-0000-000000000000'::uuid FOR UPDATE;
        IF NOT EXISTS (SELECT 1 FROM users WHERE role = 'operator' AND state = 'active') THEN
            RAISE EXCEPTION 'no active operator would remain'
                USING ERRCODE = 'check_violation', CONSTRAINT = 'users_keep_one_operator';
        END IF;
    END IF;
    RETURN NULL;
END;
$$;

DROP TRIGGER users_keep_one_admin ON users;
DROP TRIGGER users_keep_one_operator ON users;

CREATE CONSTRAINT TRIGGER users_keep_one_admin
AFTER UPDATE OF state, role, tenant_id OR DELETE ON users
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW WHEN (OLD.role = 'hospital_admin' AND OLD.state = 'active')
EXECUTE FUNCTION users_keep_one_admin();

CREATE CONSTRAINT TRIGGER users_keep_one_operator
AFTER UPDATE OF state, role, tenant_id OR DELETE ON users
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW WHEN (OLD.role = 'operator' AND OLD.state = 'active')
EXECUTE FUNCTION users_keep_one_operator();

-- 3. Accounts are never hard-deleted (removal is a tombstone, 0019; audit
--    rows and requests reference them).  No service path deletes users, so
--    the serving role loses the privilege.
REVOKE DELETE ON users FROM certsvc_app;
