-- SOC 2 CC6.1 / CC7.2, ISO 27001 A.5.15: tenant boundaries and audit
-- immutability are database invariants, not handler conventions.

-- X.509 serialNumber is a positive INTEGER. Canonical storage is its minimal
-- unsigned base-16 form: lowercase, with no leading zeroes, separators,
-- whitespace, sign or 0x prefix. Tasks 3/4 derive it with BigUint::to_str_radix(16).
CREATE DOMAIN x509_serial AS text
CONSTRAINT x509_serial_canonical CHECK (VALUE ~ '^[1-9a-f][0-9a-f]*$');

CREATE TABLE tenants (
    id uuid PRIMARY KEY,
    slug text NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    display_name text NOT NULL CHECK (length(display_name) > 0),
    plan text NOT NULL DEFAULT 'standard',
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE users (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid REFERENCES tenants(id),
    email text NOT NULL CHECK (email = lower(email) AND position('@' IN email) > 1),
    role text NOT NULL CHECK (role IN ('operator', 'hospital_admin', 'hospital_approver')),
    password_hash text NOT NULL,
    totp_secret text NOT NULL,
    is_active boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT users_tenant_role_check CHECK (
        (role = 'operator' AND tenant_id IS NULL)
        OR (role IN ('hospital_admin', 'hospital_approver') AND tenant_id IS NOT NULL)
    ),
    CONSTRAINT users_tenant_email_unique UNIQUE (tenant_id, email),
    CONSTRAINT users_tenant_id_unique UNIQUE (tenant_id, id)
);

CREATE UNIQUE INDEX users_operator_email_unique ON users (email) WHERE tenant_id IS NULL;

CREATE TABLE policies (
    tenant_id uuid PRIMARY KEY REFERENCES tenants(id),
    issuing_ca text NOT NULL DEFAULT 'shared' CHECK (issuing_ca IN ('shared', 'sub-ca')),
    delivery_mode text NOT NULL DEFAULT 'both' CHECK (delivery_mode IN ('online', 'offline', 'both')),
    board_validity_days integer NOT NULL DEFAULT 90 CHECK (board_validity_days > 0),
    workstation_validity_days integer NOT NULL DEFAULT 365 CHECK (workstation_validity_days > 0),
    recovery_validity_days integer NOT NULL DEFAULT 730 CHECK (recovery_validity_days > 0),
    allowed_key_types text[] NOT NULL DEFAULT ARRAY['rsa', 'p256']::text[] CHECK (
        cardinality(allowed_key_types) > 0
        AND allowed_key_types <@ ARRAY['rsa', 'p256']::text[]
    ),
    board_quota integer NOT NULL DEFAULT 0 CHECK (board_quota >= 0),
    workstation_quota integer NOT NULL DEFAULT 0 CHECK (workstation_quota >= 0),
    approval_mode text NOT NULL DEFAULT 'all' CHECK (approval_mode IN ('off', 'revoke+recovery', 'all')),
    renewal_reminder_days integer NOT NULL DEFAULT 30 CHECK (renewal_reminder_days >= 0),
    bundle_lifetime_days integer NOT NULL DEFAULT 90 CHECK (bundle_lifetime_days > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE boards (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    group_id uuid NOT NULL,
    board_serial text NOT NULL CHECK (length(board_serial) > 0),
    display_name text NOT NULL CHECK (length(display_name) > 0),
    enrolled_by uuid,
    last_seen_at timestamptz,
    is_active boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT boards_tenant_serial_unique UNIQUE (tenant_id, board_serial),
    CONSTRAINT boards_tenant_id_unique UNIQUE (tenant_id, id),
    CONSTRAINT boards_tenant_id_group_unique UNIQUE (tenant_id, id, group_id),
    CONSTRAINT boards_enroller_tenant_fk FOREIGN KEY (tenant_id, enrolled_by)
        REFERENCES users(tenant_id, id)
);

CREATE INDEX boards_tenant_group_idx ON boards (tenant_id, group_id);

CREATE TABLE certificates (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    group_id uuid NOT NULL,
    board_id uuid,
    serial x509_serial NOT NULL,
    kind text NOT NULL CHECK (kind IN ('board', 'workstation', 'recovery')),
    certificate_der bytea NOT NULL CHECK (octet_length(certificate_der) > 0),
    public_key_der bytea NOT NULL CHECK (octet_length(public_key_der) > 0),
    not_before timestamptz NOT NULL,
    not_after timestamptz NOT NULL CHECK (not_after > not_before),
    status text NOT NULL DEFAULT 'issued' CHECK (status IN ('issued', 'revoked', 'retired')),
    revoked_at timestamptz,
    revocation_reason text,
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT certificates_tenant_serial_unique UNIQUE (tenant_id, serial),
    CONSTRAINT certificates_tenant_id_unique UNIQUE (tenant_id, id),
    CONSTRAINT certificates_board_shape_check CHECK (
        (kind = 'board' AND board_id IS NOT NULL)
        OR (kind IN ('workstation', 'recovery') AND board_id IS NULL)
    ),
    CONSTRAINT certificates_revocation_shape_check CHECK (
        (status = 'revoked') = (revoked_at IS NOT NULL)
    ),
    CONSTRAINT certificates_board_tenant_fk FOREIGN KEY (tenant_id, board_id, group_id)
        REFERENCES boards(tenant_id, id, group_id)
);

CREATE UNIQUE INDEX certificates_one_active_recovery_per_group
    ON certificates (tenant_id, group_id)
    WHERE kind = 'recovery' AND status = 'issued';
CREATE INDEX certificates_tenant_status_idx ON certificates (tenant_id, status);

CREATE TABLE requests (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    certificate_id uuid,
    requested_by uuid NOT NULL,
    approved_by uuid,
    request_kind text NOT NULL CHECK (request_kind IN ('issue', 'renewal', 'revocation')),
    certificate_kind text NOT NULL CHECK (certificate_kind IN ('board', 'workstation', 'recovery')),
    status text NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'approved', 'issued', 'refused')),
    csr_der bytea,
    refusal_reason text,
    requested_at timestamptz NOT NULL DEFAULT now(),
    decided_at timestamptz,
    CONSTRAINT requests_tenant_id_unique UNIQUE (tenant_id, id),
    CONSTRAINT requests_two_person_check CHECK (
        approved_by IS NULL OR approved_by <> requested_by
    ),
    CONSTRAINT requests_source_shape_check CHECK (
        (request_kind = 'issue' AND csr_der IS NOT NULL)
        OR (request_kind IN ('renewal', 'revocation') AND certificate_id IS NOT NULL)
    ),
    CONSTRAINT requests_certificate_tenant_fk FOREIGN KEY (tenant_id, certificate_id)
        REFERENCES certificates(tenant_id, id),
    CONSTRAINT requests_requester_tenant_fk FOREIGN KEY (tenant_id, requested_by)
        REFERENCES users(tenant_id, id),
    CONSTRAINT requests_approver_tenant_fk FOREIGN KEY (tenant_id, approved_by)
        REFERENCES users(tenant_id, id)
);

CREATE INDEX requests_tenant_status_idx ON requests (tenant_id, status);

CREATE TABLE bundles (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    group_id uuid NOT NULL,
    seq bigint NOT NULL CHECK (seq > 0),
    issued_at timestamptz NOT NULL,
    not_after timestamptz NOT NULL CHECK (not_after > issued_at),
    signer_key_id bigint NOT NULL CHECK (signer_key_id > 0),
    artifact bytea NOT NULL CHECK (octet_length(artifact) > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT bundles_tenant_group_seq_unique UNIQUE (tenant_id, group_id, seq),
    CONSTRAINT bundles_tenant_id_unique UNIQUE (tenant_id, id)
);

CREATE INDEX bundles_tenant_group_idx ON bundles (tenant_id, group_id, seq DESC);

CREATE TABLE audit (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    actor text NOT NULL CHECK (length(actor) > 0),
    action text NOT NULL CHECK (length(action) > 0),
    certificate_serial x509_serial,
    outcome text NOT NULL CHECK (length(outcome) > 0),
    details jsonb NOT NULL DEFAULT '{}'::jsonb,
    prev_hash bytea NOT NULL CHECK (octet_length(prev_hash) = 32),
    hash bytea NOT NULL CHECK (octet_length(hash) = 32),
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX audit_tenant_id_idx ON audit (tenant_id, id);

CREATE FUNCTION reject_audit_mutation() RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    RAISE EXCEPTION 'audit is append-only';
END;
$$;

CREATE TRIGGER audit_reject_update_or_delete
BEFORE UPDATE OR DELETE ON audit
FOR EACH ROW EXECUTE FUNCTION reject_audit_mutation();

CREATE TRIGGER audit_reject_truncate
BEFORE TRUNCATE ON audit
FOR EACH STATEMENT EXECUTE FUNCTION reject_audit_mutation();

REVOKE UPDATE, DELETE, TRUNCATE ON audit FROM PUBLIC;
