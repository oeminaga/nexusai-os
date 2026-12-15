-- Zero-trust client grants carried in the v2 trust bundle (2026-12-01,
-- spec docs/superpowers/specs/2026-12-01-zt-policy-from-trust-bundle-design.md,
-- "Resolved after builder review").  SOC 2 CC6.1 / CC6.3 / CC8.1, ISO 27001
-- A.5.15 / A.5.18 / A.8.2, HIPAA 164.308(a)(4) + 164.312(a)(1), NIST SP
-- 800-207 (certsvc is the policy decision point; the board enforces).
--
-- A client is a CLIENT certificate (kind 'workstation') of one tenant and
-- group.  The board sees only fingerprint (sha256 of the certificate DER),
-- scope mask and client_id (= zt_clients.id, a u32 on the wire).  Grant,
-- scope change and revoke each need a second, independent person
-- (zt_client_requests, the same rules as policy_requests: approver role,
-- not the requester, users::inviter_related false, pending TTL).  A renewal
-- with unchanged scope moves the grant to the successor's fingerprint with
-- no approval and puts the old fingerprint in zt_revoked_fps.

-- 1. The client records.  id is the wire client_id: bounded to u32.
CREATE TABLE zt_clients (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY
        CHECK (id BETWEEN 1 AND 4294967295),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    group_id uuid NOT NULL,
    certificate_id uuid NOT NULL,
    fingerprint bytea NOT NULL CHECK (octet_length(fingerprint) = 32),
    -- Bits come from crates/nxcert-bundle/zt_scopes.json (all below 2^63);
    -- unknown bits are refused by the service at request time.
    scope_mask bigint NOT NULL CHECK (scope_mask > 0),
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'revoked')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    revoked_at timestamptz,
    CONSTRAINT zt_clients_tenant_id_unique UNIQUE (tenant_id, id),
    CONSTRAINT zt_clients_fp_per_group_unique UNIQUE (tenant_id, group_id, fingerprint),
    CONSTRAINT zt_clients_certificate_tenant_fk FOREIGN KEY (tenant_id, certificate_id)
        REFERENCES certificates(tenant_id, id),
    CONSTRAINT zt_clients_revocation_shape_check CHECK (
        (state = 'revoked') = (revoked_at IS NOT NULL)
    )
);

-- One live grant per certificate.
CREATE UNIQUE INDEX zt_clients_one_active_per_certificate
    ON zt_clients (tenant_id, certificate_id) WHERE state = 'active';
CREATE INDEX zt_clients_group_idx ON zt_clients (tenant_id, group_id);

-- A revoked client stays revoked (no way back to active).
CREATE FUNCTION zt_clients_revoked_is_final() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.state = 'revoked' THEN
        RAISE EXCEPTION 'zt client % is revoked, a final state', OLD.id
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER zt_clients_revoked_is_final
BEFORE UPDATE ON zt_clients
FOR EACH ROW EXECUTE FUNCTION zt_clients_revoked_is_final();

-- 2. Every fingerprint that must never authenticate again in its group:
--    a revoked client (by a zero-trust revoke or by revoking its
--    certificate), or the predecessor of a renewal carry-over.  Write-once.
--    certificate_id names the certificate the fingerprint belongs to; it
--    decides how long the entry is carried (fix round 1, 2026-12-01): a
--    bundle lists it while that certificate's not_after is later than
--    now - (the tenant's bundle_lifetime_days + 7 days).  Past that the
--    certificate is expired on every board whose clock is set (the board
--    refuses an expired granted leaf, deny reason cert-expired), so the
--    entry leaves revoked_fp; the row itself stays.  MAX_REVOKED_FP (4096)
--    is counted after that filter; above it the build is refused, entries
--    are never dropped early.
CREATE TABLE zt_revoked_fps (
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    group_id uuid NOT NULL,
    fingerprint bytea NOT NULL CHECK (octet_length(fingerprint) = 32),
    client_id bigint NOT NULL,
    certificate_id uuid NOT NULL,
    reason text NOT NULL CHECK (reason IN ('revoke', 'certificate_revoked', 'renew_carry')),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, group_id, fingerprint),
    CONSTRAINT zt_revoked_fps_client_fk FOREIGN KEY (tenant_id, client_id)
        REFERENCES zt_clients(tenant_id, id),
    CONSTRAINT zt_revoked_fps_certificate_fk FOREIGN KEY (tenant_id, certificate_id)
        REFERENCES certificates(tenant_id, id)
);

-- 3. Write-once history of every change to a client record.
CREATE TABLE zt_client_history (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    client_id bigint NOT NULL,
    event text NOT NULL CHECK (
        event IN ('grant', 'scope', 'revoke', 'certificate_revoked', 'renew_carry')
    ),
    group_id uuid NOT NULL,
    certificate_id uuid NOT NULL,
    fingerprint bytea NOT NULL CHECK (octet_length(fingerprint) = 32),
    scope_mask bigint NOT NULL,
    request_id uuid,
    actor text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT zt_client_history_client_fk FOREIGN KEY (tenant_id, client_id)
        REFERENCES zt_clients(tenant_id, id)
);

CREATE INDEX zt_client_history_client_idx ON zt_client_history (tenant_id, client_id, id);

CREATE FUNCTION zt_reject_mutation() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '% is write-once', TG_TABLE_NAME USING ERRCODE = 'insufficient_privilege';
END;
$$;

CREATE TRIGGER zt_revoked_fps_write_once
BEFORE UPDATE OR DELETE ON zt_revoked_fps
FOR EACH ROW EXECUTE FUNCTION zt_reject_mutation();
CREATE TRIGGER zt_revoked_fps_no_truncate
BEFORE TRUNCATE ON zt_revoked_fps
FOR EACH STATEMENT EXECUTE FUNCTION zt_reject_mutation();
CREATE TRIGGER zt_client_history_write_once
BEFORE UPDATE OR DELETE ON zt_client_history
FOR EACH ROW EXECUTE FUNCTION zt_reject_mutation();
CREATE TRIGGER zt_client_history_no_truncate
BEFORE TRUNCATE ON zt_client_history
FOR EACH STATEMENT EXECUTE FUNCTION zt_reject_mutation();

-- 4. Two-person requests, shaped like policy_requests (0012/0013/0019).
--    decided_by has no tenant FK: an operator disabling a requester cancels
--    with its own id (user_requests::cancel_requests_of).
CREATE TABLE zt_client_requests (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    request_kind text NOT NULL CHECK (request_kind IN ('grant', 'scope', 'revoke')),
    requested_by uuid NOT NULL,
    decided_by uuid REFERENCES users(id),
    status text NOT NULL DEFAULT 'pending' CHECK (
        status IN ('pending', 'applied', 'refused', 'withdrawn', 'expired', 'cancelled')
    ),
    certificate_id uuid,
    client_id bigint,
    scope_mask bigint CHECK (scope_mask IS NULL OR scope_mask > 0),
    refusal_reason text CHECK (
        refusal_reason IS NULL OR length(refusal_reason) BETWEEN 1 AND 256
    ),
    requested_at timestamptz NOT NULL DEFAULT now(),
    decided_at timestamptz,
    CONSTRAINT zt_client_requests_tenant_id_unique UNIQUE (tenant_id, id),
    CONSTRAINT zt_client_requests_requester_tenant_fk FOREIGN KEY (tenant_id, requested_by)
        REFERENCES users(tenant_id, id),
    CONSTRAINT zt_client_requests_certificate_tenant_fk FOREIGN KEY (tenant_id, certificate_id)
        REFERENCES certificates(tenant_id, id),
    CONSTRAINT zt_client_requests_client_tenant_fk FOREIGN KEY (tenant_id, client_id)
        REFERENCES zt_clients(tenant_id, id),
    CONSTRAINT zt_client_requests_shape_check CHECK (
        (request_kind = 'grant' AND certificate_id IS NOT NULL AND scope_mask IS NOT NULL)
        OR (request_kind = 'scope' AND client_id IS NOT NULL AND scope_mask IS NOT NULL)
        OR (request_kind = 'revoke' AND client_id IS NOT NULL AND scope_mask IS NULL)
    ),
    CONSTRAINT zt_client_requests_two_person_check CHECK (
        (status NOT IN ('applied', 'refused')
            OR (decided_by IS NOT NULL AND decided_by <> requested_by))
        AND (status <> 'refused' OR refusal_reason IS NOT NULL)
        AND (status <> 'withdrawn'
            OR (decided_by IS NOT NULL AND decided_by = requested_by))
        AND (status <> 'expired' OR decided_by IS NULL)
        AND (status <> 'cancelled' OR decided_by IS NOT NULL)
    )
);

CREATE UNIQUE INDEX zt_client_requests_one_pending_grant
    ON zt_client_requests (tenant_id, certificate_id)
    WHERE status = 'pending' AND request_kind = 'grant';
CREATE UNIQUE INDEX zt_client_requests_one_pending_change
    ON zt_client_requests (tenant_id, client_id)
    WHERE status = 'pending' AND request_kind IN ('scope', 'revoke');
CREATE INDEX zt_client_requests_tenant_time_idx
    ON zt_client_requests (tenant_id, requested_at);

CREATE TRIGGER zt_client_requests_terminal_guard
BEFORE UPDATE OF status ON zt_client_requests
FOR EACH ROW EXECUTE FUNCTION certsvc_refuse_terminal_exit(
    'applied', 'refused', 'withdrawn', 'expired', 'cancelled');

-- 0005: later migrations that add tables must GRANT to certsvc_app
-- explicitly.  History and revoked fingerprints are insert-only.
-- Fix round 1: UPDATE only on the columns a grant change, a revoke or a
-- renewal carry rewrites; id, tenant_id and created_at stay as inserted.
GRANT SELECT, INSERT ON zt_clients TO certsvc_app;
GRANT UPDATE (group_id, certificate_id, fingerprint, scope_mask, state, updated_at, revoked_at)
    ON zt_clients TO certsvc_app;
GRANT SELECT, INSERT ON zt_revoked_fps TO certsvc_app;
GRANT SELECT, INSERT ON zt_client_history TO certsvc_app;
GRANT SELECT, INSERT, UPDATE ON zt_client_requests TO certsvc_app;
