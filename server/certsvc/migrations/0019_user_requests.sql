-- Production gate I6, part 2: account changes under two-person control
-- (SOC 2 CC6.1 logical access / CC6.2 provisioning and deprovisioning /
-- CC6.3 role changes, ISO 27001 A.5.3 segregation of duties / A.5.16
-- identity management / A.5.18 access rights, HIPAA 164.308(a)(3)(ii)(C)
-- termination procedures, 164.308(a)(4) information access management;
-- design section 3, rulings 3, 6 and 7).  2026-11-27.
--
-- 1. user_requests: an account change that weakens two-person control
--    (users::needs_second_person: creating, enabling or promoting an admin,
--    disabling or removing an admin, any credential reset, and operator
--    changes once two operators exist) is stored here and takes effect only
--    when a SECOND person approves it (users::decide_request).  Shaped like
--    policy_requests (0012/0013), plus:
--      tenant_id   the target's tenant; the system tenant (nil UUID, 0017)
--                  for operator accounts;
--      target_user NULL only for 'create' (the account does not exist yet;
--                  payload carries the address and role);
--      'cancelled' the requester was disabled or removed while it waited
--                  (ruling 6): decided_by is the person who disabled them,
--                  never the requester.
--    requested_by and decided_by reference users(id) without the tenant:
--    an operator (tenant NULL) may request or approve a hospital change.
--    Nobody requests a change of their own account, and nobody approves or
--    refuses one aimed at themselves.  One pending request per target and
--    per created address.  Rows are never deleted.
CREATE TABLE user_requests (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    target_user uuid REFERENCES users(id),
    action text NOT NULL CHECK (
        action IN ('create', 'enable', 'disable', 'remove', 'change_role',
                   'reset_credentials')
    ),
    payload jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(payload) = 'object'),
    requested_by uuid NOT NULL REFERENCES users(id),
    decided_by uuid REFERENCES users(id),
    status text NOT NULL DEFAULT 'pending' CHECK (
        status IN ('pending', 'applied', 'refused', 'withdrawn', 'expired', 'cancelled')
    ),
    refusal_reason text CHECK (
        refusal_reason IS NULL OR length(refusal_reason) BETWEEN 1 AND 256
    ),
    requested_at timestamptz NOT NULL DEFAULT now(),
    decided_at timestamptz,
    CONSTRAINT user_requests_target_shape_check CHECK (
        (action = 'create') = (target_user IS NULL)
        AND (action <> 'create' OR (payload ? 'email' AND payload ? 'role'))
        AND (action <> 'change_role' OR payload ? 'role')
    ),
    CONSTRAINT user_requests_not_own_account_check CHECK (
        target_user IS DISTINCT FROM requested_by
    ),
    CONSTRAINT user_requests_two_person_check CHECK (
        (status NOT IN ('applied', 'refused')
            OR (decided_by IS NOT NULL AND decided_by <> requested_by
                AND decided_by IS DISTINCT FROM target_user))
        AND (status <> 'refused' OR refusal_reason IS NOT NULL)
        AND (status <> 'withdrawn'
            OR (decided_by IS NOT NULL AND decided_by = requested_by))
        AND (status <> 'expired' OR decided_by IS NULL)
        AND (status <> 'cancelled'
            OR (decided_by IS NOT NULL AND decided_by <> requested_by))
        AND ((status = 'pending') = (decided_at IS NULL))
    )
);

CREATE UNIQUE INDEX user_requests_one_pending_target
    ON user_requests (target_user) WHERE status = 'pending';
CREATE UNIQUE INDEX user_requests_one_pending_create
    ON user_requests ((payload->>'email')) WHERE status = 'pending' AND action = 'create';
CREATE INDEX user_requests_tenant_time_idx ON user_requests (tenant_id, requested_at);
CREATE INDEX user_requests_pending_age_idx ON user_requests (requested_at)
    WHERE status = 'pending';
CREATE INDEX user_requests_requester_pending_idx ON user_requests (requested_by)
    WHERE status = 'pending';

CREATE TRIGGER user_requests_terminal_guard
BEFORE UPDATE OF status ON user_requests
FOR EACH ROW EXECUTE FUNCTION certsvc_refuse_terminal_exit(
    'applied', 'refused', 'withdrawn', 'expired', 'cancelled');

-- 2. 'cancelled' on certificate and policy requests (ruling 6).  Reusing
--    'refused' or 'expired' would make the audit trail say something that
--    did not happen.  A retry-needed revocation is never cancelled: OpenBao
--    already revoked serials for it, so it stays pending for an approver to
--    complete or abandon (0013).
--    decided_by of a cancellation may be an OPERATOR (tenant NULL), which
--    the (tenant_id, decided_by) foreign key of 0012 cannot reference.  The
--    key now goes through decider_tenant_id, NULL exactly for 'cancelled'
--    (MATCH SIMPLE skips it), and a plain key on decided_by keeps every
--    decider a real account: every other decision stays bound to the
--    tenant's own users.
ALTER TABLE requests DROP CONSTRAINT requests_status_check;
ALTER TABLE requests DROP CONSTRAINT requests_refusal_shape_check;
ALTER TABLE requests DROP CONSTRAINT requests_decider_tenant_fk;
ALTER TABLE requests
    ADD COLUMN decider_tenant_id uuid
        GENERATED ALWAYS AS (CASE WHEN status = 'cancelled' THEN NULL ELSE tenant_id END) STORED,
    ADD CONSTRAINT requests_status_check CHECK (
        status IN ('pending', 'approved', 'issued', 'refused', 'withdrawn', 'expired',
                   'abandoned', 'cancelled')
    ),
    ADD CONSTRAINT requests_refusal_shape_check CHECK (
        (status <> 'refused'
            OR (decided_by IS NOT NULL AND decided_by <> requested_by
                AND refusal_reason IS NOT NULL))
        AND (status <> 'withdrawn'
            OR (decided_by IS NOT NULL AND decided_by = requested_by))
        AND (status <> 'expired' OR decided_by IS NULL)
        AND (status <> 'abandoned'
            OR (retry_needed AND decided_by IS NOT NULL AND decided_by <> requested_by
                AND refusal_reason IS NOT NULL))
        AND (status <> 'cancelled'
            OR (NOT retry_needed AND decided_by IS NOT NULL AND decided_by <> requested_by))
    ),
    ADD CONSTRAINT requests_decider_tenant_fk FOREIGN KEY (decider_tenant_id, decided_by)
        REFERENCES users(tenant_id, id),
    ADD CONSTRAINT requests_decider_fk FOREIGN KEY (decided_by) REFERENCES users(id);

ALTER TABLE policy_requests DROP CONSTRAINT policy_requests_status_check;
ALTER TABLE policy_requests DROP CONSTRAINT policy_requests_two_person_check;
ALTER TABLE policy_requests DROP CONSTRAINT policy_requests_decider_tenant_fk;
ALTER TABLE policy_requests
    ADD COLUMN decider_tenant_id uuid
        GENERATED ALWAYS AS (CASE WHEN status = 'cancelled' THEN NULL ELSE tenant_id END) STORED,
    ADD CONSTRAINT policy_requests_status_check CHECK (
        status IN ('pending', 'applied', 'refused', 'withdrawn', 'expired', 'cancelled')
    ),
    ADD CONSTRAINT policy_requests_two_person_check CHECK (
        (status NOT IN ('applied', 'refused')
            OR (decided_by IS NOT NULL AND decided_by <> requested_by))
        AND (status <> 'refused' OR refusal_reason IS NOT NULL)
        AND (status <> 'withdrawn'
            OR (decided_by IS NOT NULL AND decided_by = requested_by))
        AND (status <> 'expired' OR decided_by IS NULL)
        AND (status <> 'cancelled'
            OR (decided_by IS NOT NULL AND decided_by <> requested_by))
    ),
    ADD CONSTRAINT policy_requests_decider_tenant_fk FOREIGN KEY (decider_tenant_id, decided_by)
        REFERENCES users(tenant_id, id),
    ADD CONSTRAINT policy_requests_decider_fk FOREIGN KEY (decided_by) REFERENCES users(id);

DROP TRIGGER requests_terminal_guard ON requests;
CREATE TRIGGER requests_terminal_guard
BEFORE UPDATE OF status ON requests
FOR EACH ROW EXECUTE FUNCTION certsvc_refuse_terminal_exit(
    'issued', 'refused', 'withdrawn', 'expired', 'abandoned', 'cancelled');

DROP TRIGGER policy_requests_terminal_guard ON policy_requests;
CREATE TRIGGER policy_requests_terminal_guard
BEFORE UPDATE OF status ON policy_requests
FOR EACH ROW EXECUTE FUNCTION certsvc_refuse_terminal_exit(
    'applied', 'refused', 'withdrawn', 'expired', 'cancelled');

-- 3. A tenant's last active admin and the last active operator can never be
--    disabled, removed or demoted (design section 3).  users.rs checks it
--    under the tenant-row lock; these DEFERRED constraint triggers enforce
--    it for any writer, the serving login's raw SQL included, at commit:
--    they lock the same tenant row (the system row for operators), so two
--    concurrent transactions that each take away one of the last two
--    admins serialise and the second one fails.  A credential reset
--    (active -> invited) is not a removal: it is exactly what the last admin
--    needs after losing a factor (break-glass).  The error carries the
--    trigger's name as its CONSTRAINT, which users.rs maps to LastAdmin /
--    LastOperator.  Owned by the migrator: ALTER TABLE ... DISABLE TRIGGER
--    needs ownership, which certsvc_app never has (0015,
--    tests/privilege.rs).
CREATE FUNCTION users_keep_one_admin() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' OR NOT (NEW.role = 'hospital_admin'
                                AND NEW.state IN ('active', 'invited')) THEN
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

CREATE FUNCTION users_keep_one_operator() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'DELETE' OR NOT (NEW.role = 'operator'
                                AND NEW.state IN ('active', 'invited')) THEN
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

REVOKE ALL ON FUNCTION users_keep_one_admin() FROM PUBLIC;
REVOKE ALL ON FUNCTION users_keep_one_operator() FROM PUBLIC;

CREATE CONSTRAINT TRIGGER users_keep_one_admin
AFTER UPDATE OF state, role OR DELETE ON users
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW WHEN (OLD.role = 'hospital_admin' AND OLD.state = 'active')
EXECUTE FUNCTION users_keep_one_admin();

CREATE CONSTRAINT TRIGGER users_keep_one_operator
AFTER UPDATE OF state, role OR DELETE ON users
DEFERRABLE INITIALLY DEFERRED
FOR EACH ROW WHEN (OLD.role = 'operator' AND OLD.state = 'active')
EXECUTE FUNCTION users_keep_one_operator();

-- 4. ever_enrolled: the account has held credentials at some point.  A
--    never-enrolled invited account may be re-invited by whoever could have
--    created it alone (a lost or expired invite); anything else is a
--    two-person reset.  Sticky by trigger: set whenever a password is
--    stored, never cleared, whatever the writer (a reset wipes the
--    credentials, not the fact).
ALTER TABLE users ADD COLUMN ever_enrolled boolean NOT NULL DEFAULT false;
UPDATE users SET ever_enrolled = true WHERE password_hash IS NOT NULL;

CREATE FUNCTION users_ever_enrolled_sticky() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    NEW.ever_enrolled := NEW.ever_enrolled OR NEW.password_hash IS NOT NULL
        OR (TG_OP = 'UPDATE' AND OLD.ever_enrolled);
    RETURN NEW;
END;
$$;

REVOKE ALL ON FUNCTION users_ever_enrolled_sticky() FROM PUBLIC;

CREATE TRIGGER users_ever_enrolled_sticky
BEFORE INSERT OR UPDATE ON users
FOR EACH ROW EXECUTE FUNCTION users_ever_enrolled_sticky();

-- 5. Break-glass markers (design section 3, ruling 3).  A console reset
--    (`certsvc user reset <email> --break-glass`, kind 'reset') or a console
--    operator creation once two operators exist (kind 'console_override')
--    leaves a row that keeps a banner on the target's tenant dashboard (the
--    system tenant: the operator page) until ANOTHER user acknowledges it.
--    The audit rows themselves are written in the same transaction, so
--    neither can be suppressed.
CREATE TABLE break_glass_events (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    target_user uuid NOT NULL REFERENCES users(id),
    kind text NOT NULL CHECK (kind IN ('reset', 'console_override')),
    created_at timestamptz NOT NULL DEFAULT now(),
    acknowledged_by uuid REFERENCES users(id),
    acknowledged_at timestamptz,
    CONSTRAINT break_glass_events_ack_shape_check CHECK (
        (acknowledged_by IS NULL) = (acknowledged_at IS NULL)
        AND acknowledged_by IS DISTINCT FROM target_user
    )
);

CREATE INDEX break_glass_events_pending_idx ON break_glass_events (tenant_id)
    WHERE acknowledged_at IS NULL;

-- 0015: no default grants; every grant is stated here.
GRANT SELECT, INSERT, UPDATE ON user_requests TO certsvc_app;
GRANT SELECT, INSERT, UPDATE ON break_glass_events TO certsvc_app;
