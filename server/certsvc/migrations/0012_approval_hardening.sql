-- SOC 2 CC6.1 / CC6.3 / CC8.1, ISO 27001 A.5.3 / A.8.32, HIPAA
-- 164.308(a)(4) (whole-service review C1 / I2, 2026-11-26): two-person
-- control cannot be switched off by one person, and a pending request can be
-- refused, withdrawn or expire instead of waiting forever.
--
-- 1. Certificate requests gain three terminal states besides 'issued':
--      'refused'   an approver other than the requester declined it
--                  (decided_by, refusal_reason);
--      'withdrawn' the requester took it back (decided_by = requested_by);
--      'expired'   it stayed pending longer than
--                  issuance::PENDING_REQUEST_TTL_DAYS (decided_by NULL).
--    None of them can ever execute: approval is
--    `UPDATE ... WHERE status = 'pending'` and re-checks the age.
--    The column CHECK from 0001 is named requests_status_check (PostgreSQL's
--    default name for a column constraint).
ALTER TABLE requests DROP CONSTRAINT requests_status_check;
ALTER TABLE requests
    ADD CONSTRAINT requests_status_check CHECK (
        status IN ('pending', 'approved', 'issued', 'refused', 'withdrawn', 'expired')
    ),
    ADD COLUMN decided_by uuid,
    ADD CONSTRAINT requests_decider_tenant_fk FOREIGN KEY (tenant_id, decided_by)
        REFERENCES users(tenant_id, id),
    ADD CONSTRAINT requests_refusal_reason_bound CHECK (
        refusal_reason IS NULL OR length(refusal_reason) BETWEEN 1 AND 256
    ),
    -- A refusal is a second person's decision; a withdrawal is the
    -- requester's own; an expiry is nobody's.
    ADD CONSTRAINT requests_refusal_shape_check CHECK (
        (status <> 'refused'
            OR (decided_by IS NOT NULL AND decided_by <> requested_by
                AND refusal_reason IS NOT NULL))
        AND (status <> 'withdrawn' OR decided_by = requested_by)
        AND (status <> 'expired' OR decided_by IS NULL)
    );

-- 2. Policy change requests.  A hospital-policy change that WEAKENS control
--    (policy::weakened_fields) is stored here and takes effect only when an
--    active approver of the tenant other than the requester approves it.
--    base_policy is the policy the requester saw; approval refuses when the
--    live policy no longer equals it, so the approver always approves the
--    exact change shown.  At most one pending request per tenant.
CREATE TABLE policy_requests (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    requested_by uuid NOT NULL,
    decided_by uuid,
    status text NOT NULL DEFAULT 'pending' CHECK (
        status IN ('pending', 'applied', 'refused', 'withdrawn', 'expired')
    ),
    base_policy jsonb NOT NULL,
    proposed_policy jsonb NOT NULL,
    weakened_fields text[] NOT NULL CHECK (cardinality(weakened_fields) > 0),
    refusal_reason text CHECK (
        refusal_reason IS NULL OR length(refusal_reason) BETWEEN 1 AND 256
    ),
    requested_at timestamptz NOT NULL DEFAULT now(),
    decided_at timestamptz,
    CONSTRAINT policy_requests_tenant_id_unique UNIQUE (tenant_id, id),
    CONSTRAINT policy_requests_requester_tenant_fk FOREIGN KEY (tenant_id, requested_by)
        REFERENCES users(tenant_id, id),
    CONSTRAINT policy_requests_decider_tenant_fk FOREIGN KEY (tenant_id, decided_by)
        REFERENCES users(tenant_id, id),
    CONSTRAINT policy_requests_two_person_check CHECK (
        (status NOT IN ('applied', 'refused')
            OR (decided_by IS NOT NULL AND decided_by <> requested_by))
        AND (status <> 'refused' OR refusal_reason IS NOT NULL)
        AND (status <> 'withdrawn' OR decided_by = requested_by)
        AND (status <> 'expired' OR decided_by IS NULL)
    )
);

CREATE UNIQUE INDEX policy_requests_one_pending
    ON policy_requests (tenant_id) WHERE status = 'pending';
CREATE INDEX policy_requests_tenant_time_idx ON policy_requests (tenant_id, requested_at);
CREATE INDEX requests_pending_age_idx ON requests (requested_at) WHERE status = 'pending';

-- 0005: later migrations that add tables must GRANT to certsvc_app
-- explicitly.  Rows are never deleted by the service.
GRANT SELECT, INSERT, UPDATE ON policy_requests TO certsvc_app;
