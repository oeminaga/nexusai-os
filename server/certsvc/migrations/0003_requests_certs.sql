-- SOC 2 CC6.1 / CC6.2, ISO 27001 A.8.24: issuing-CA metadata is public,
-- tenant-bound configuration. CA private keys are never accepted or stored.
CREATE TABLE issuing_cas (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    selection text NOT NULL CHECK (selection IN ('shared', 'sub-ca')),
    mount text NOT NULL CHECK (mount ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    role_board text NOT NULL CHECK (role_board ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    role_workstation text NOT NULL CHECK (role_workstation ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    role_recovery text NOT NULL CHECK (role_recovery ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    certificate_der bytea NOT NULL CHECK (octet_length(certificate_der) > 0),
    externally_provisioned boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT issuing_cas_tenant_id_unique UNIQUE (tenant_id, id),
    CONSTRAINT issuing_cas_tenant_selection_unique UNIQUE (tenant_id, selection),
    CONSTRAINT issuing_cas_board_role_unique UNIQUE (mount, role_board),
    CONSTRAINT issuing_cas_workstation_role_unique UNIQUE (mount, role_workstation),
    CONSTRAINT issuing_cas_recovery_role_unique UNIQUE (mount, role_recovery)
);

ALTER TABLE requests
    ADD COLUMN group_id uuid,
    ADD COLUMN board_id uuid,
    ADD COLUMN assigned_name text CHECK (assigned_name IS NULL OR length(assigned_name) BETWEEN 1 AND 64),
    ADD COLUMN public_key_der bytea,
    ADD COLUMN validity_days integer CHECK (validity_days IS NULL OR validity_days BETWEEN 1 AND 3650),
    ADD COLUMN issuing_ca_id uuid,
    ADD COLUMN result_certificate_id uuid,
    ADD COLUMN replaces_certificate_id uuid,
    ADD COLUMN approval_required boolean,
    ADD COLUMN revocation_reason text CHECK (
        revocation_reason IS NULL OR length(revocation_reason) BETWEEN 1 AND 256
    );

ALTER TABLE certificates
    ADD COLUMN request_id uuid,
    ADD COLUMN issuing_ca_id uuid,
    ADD COLUMN csr_der bytea,
    ADD COLUMN assigned_name text CHECK (assigned_name IS NULL OR length(assigned_name) BETWEEN 1 AND 64),
    ADD COLUMN renewed_from_id uuid;

ALTER TABLE requests
    ADD CONSTRAINT requests_group_board_tenant_fk
        FOREIGN KEY (tenant_id, board_id, group_id)
        REFERENCES boards(tenant_id, id, group_id),
    ADD CONSTRAINT requests_issuing_ca_tenant_fk
        FOREIGN KEY (tenant_id, issuing_ca_id)
        REFERENCES issuing_cas(tenant_id, id),
    ADD CONSTRAINT requests_result_certificate_tenant_fk
        FOREIGN KEY (tenant_id, result_certificate_id)
        REFERENCES certificates(tenant_id, id),
    ADD CONSTRAINT requests_replaced_certificate_tenant_fk
        FOREIGN KEY (tenant_id, replaces_certificate_id)
        REFERENCES certificates(tenant_id, id);

ALTER TABLE certificates
    ADD CONSTRAINT certificates_request_tenant_fk
        FOREIGN KEY (tenant_id, request_id)
        REFERENCES requests(tenant_id, id),
    ADD CONSTRAINT certificates_issuing_ca_tenant_fk
        FOREIGN KEY (tenant_id, issuing_ca_id)
        REFERENCES issuing_cas(tenant_id, id),
    ADD CONSTRAINT certificates_renewed_from_tenant_fk
        FOREIGN KEY (tenant_id, renewed_from_id)
        REFERENCES certificates(tenant_id, id),
    ADD CONSTRAINT certificates_revocation_reason_bound
        CHECK (revocation_reason IS NULL OR length(revocation_reason) BETWEEN 1 AND 256);

CREATE UNIQUE INDEX certificates_one_result_per_request
    ON certificates (tenant_id, request_id) WHERE request_id IS NOT NULL;
CREATE UNIQUE INDEX requests_one_result_certificate
    ON requests (tenant_id, result_certificate_id) WHERE result_certificate_id IS NOT NULL;
CREATE INDEX certificates_tenant_issuer_idx ON certificates (tenant_id, issuing_ca_id, status);
CREATE INDEX requests_tenant_group_idx ON requests (tenant_id, group_id, status);
