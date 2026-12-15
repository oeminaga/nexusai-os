-- SOC 2 CC6.1 / CC6.2: only hashes of opaque session and CSRF tokens are
-- durable. Hospital sessions are bound to the same tenant as their user.
CREATE TABLE sessions (
    token_hash bytea PRIMARY KEY CHECK (octet_length(token_hash) = 32),
    user_id uuid NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    tenant_id uuid REFERENCES tenants(id) ON DELETE CASCADE,
    csrf_hash bytea NOT NULL CHECK (octet_length(csrf_hash) = 32),
    created_at timestamptz NOT NULL,
    last_seen_at timestamptz NOT NULL,
    idle_expires_at timestamptz NOT NULL,
    absolute_expires_at timestamptz NOT NULL,
    CONSTRAINT sessions_user_tenant_fk FOREIGN KEY (tenant_id, user_id)
        REFERENCES users(tenant_id, id) ON DELETE CASCADE,
    CONSTRAINT sessions_expiry_order_check CHECK (
        absolute_expires_at >= created_at
        AND idle_expires_at <= absolute_expires_at
    )
);

-- Email is the sole login identifier, so it must resolve to exactly one
-- account across all hospitals; otherwise authentication could select the
-- wrong tenant when two hospitals register the same address.
CREATE UNIQUE INDEX users_email_global_unique ON users (email);

CREATE INDEX sessions_user_tenant_idx ON sessions (user_id, tenant_id);
CREATE INDEX sessions_expiry_idx ON sessions (idle_expires_at, absolute_expires_at);

ALTER TABLE policies
    ADD COLUMN rsa_key_sizes integer[] NOT NULL DEFAULT ARRAY[2048, 3072, 4096]::integer[],
    ADD CONSTRAINT policies_validity_upper_bounds_check CHECK (
        board_validity_days <= 3650
        AND workstation_validity_days <= 3650
        AND recovery_validity_days <= 3650
    ),
    ADD CONSTRAINT policies_bundle_lifetime_upper_bound_check CHECK (bundle_lifetime_days <= 365),
    ADD CONSTRAINT policies_quota_upper_bounds_check CHECK (
        board_quota <= 100000
        AND workstation_quota <= 100000
    ),
    ADD CONSTRAINT policies_reminder_compatibility_check CHECK (
        renewal_reminder_days <= 3650
        AND renewal_reminder_days < board_validity_days
        AND renewal_reminder_days < workstation_validity_days
        AND renewal_reminder_days < recovery_validity_days
    ),
    ADD CONSTRAINT policies_rsa_key_sizes_check CHECK (
        rsa_key_sizes <@ ARRAY[2048, 3072, 4096]::integer[]
        AND (
            ('rsa' = ANY(allowed_key_types) AND cardinality(rsa_key_sizes) > 0)
            OR ('rsa' <> ALL(allowed_key_types) AND cardinality(rsa_key_sizes) = 0)
        )
    );
