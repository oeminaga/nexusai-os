-- Device management, `nxmdm 2` (2026-12-26, spec
-- docs/superpowers/specs/2026-12-25-nxmdm-2-design.md section 9).  SOC 2
-- CC6.1 / CC8.1, ISO 27001 A.5.15 / A.8.9 / A.8.32, HIPAA 164.312(b).
--
-- The service hands signed profiles to boards and keeps their reports.  It
-- holds PUBLIC keys only: the hospital signs, the device checks.

-- 1. The hospital's signing keys, registered by an operator at the console.
--    One key never for two tenants, not even one that was replaced.
CREATE TABLE mdm_keys (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants(id),
    ed25519 bytea NOT NULL UNIQUE CHECK (octet_length(ed25519) = 32),
    mldsa65 bytea NOT NULL CHECK (octet_length(mldsa65) = 1952),
    -- A btree entry cannot hold the 1952-byte key.
    mldsa65_sha256 bytea NOT NULL UNIQUE GENERATED ALWAYS AS (sha256(mldsa65)) STORED,
    created_at timestamptz NOT NULL DEFAULT now(),
    replaced_at timestamptz
);
CREATE UNIQUE INDEX mdm_keys_one_active ON mdm_keys (tenant_id) WHERE replaced_at IS NULL;

-- 2. The id a board answers to (`make flash DEVICE_ID=`).  No row: the board
--    is not managed.
CREATE TABLE mdm_boards (
    tenant_id uuid NOT NULL,
    board_id uuid NOT NULL,
    device_id text NOT NULL CHECK (device_id ~ '^[a-z0-9_-]{1,24}$' AND device_id <> 'unset'),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, board_id),
    CONSTRAINT mdm_boards_device_unique UNIQUE (tenant_id, device_id),
    CONSTRAINT mdm_boards_board_tenant_fk FOREIGN KEY (tenant_id, board_id)
        REFERENCES boards(tenant_id, id)
);

-- 3. Uploaded profiles with their approval.  What was uploaded never changes;
--    the grant below leaves only the decision columns writable.
CREATE TABLE mdm_profiles (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL,
    board_id uuid NOT NULL,
    device_id text NOT NULL,
    seq bigint NOT NULL CHECK (seq > 0),
    body bytea NOT NULL CHECK (octet_length(body) BETWEEN 1 AND 4096),
    signature bytea NOT NULL CHECK (octet_length(signature) BETWEEN 1 AND 8192),
    uploaded_by uuid NOT NULL,
    uploaded_at timestamptz NOT NULL DEFAULT now(),
    status text NOT NULL DEFAULT 'pending' CHECK (
        status IN ('pending', 'approved', 'refused', 'withdrawn', 'expired', 'cancelled')
    ),
    decided_by uuid REFERENCES users(id),
    decided_at timestamptz,
    refusal_reason text CHECK (
        refusal_reason IS NULL OR length(refusal_reason) BETWEEN 1 AND 256
    ),
    withdrawn_by uuid REFERENCES users(id),
    withdrawn_at timestamptz,
    -- When the board first fetched it.
    fetched_at timestamptz,
    CONSTRAINT mdm_profiles_tenant_id_unique UNIQUE (tenant_id, id),
    CONSTRAINT mdm_profiles_seq_unique UNIQUE (tenant_id, board_id, seq),
    CONSTRAINT mdm_profiles_board_tenant_fk FOREIGN KEY (tenant_id, board_id)
        REFERENCES boards(tenant_id, id),
    CONSTRAINT mdm_profiles_uploader_tenant_fk FOREIGN KEY (tenant_id, uploaded_by)
        REFERENCES users(tenant_id, id),
    -- Always two people; there is no tenant setting for it.
    CONSTRAINT mdm_profiles_two_person_check CHECK (
        (status NOT IN ('approved', 'refused')
            OR (decided_by IS NOT NULL AND decided_by <> uploaded_by))
        AND (status <> 'refused' OR refusal_reason IS NOT NULL)
        AND ((status = 'withdrawn') = (withdrawn_by IS NOT NULL))
    )
);
CREATE INDEX mdm_profiles_board_idx ON mdm_profiles (tenant_id, board_id, seq DESC);

CREATE TRIGGER mdm_profiles_terminal_guard
BEFORE UPDATE OF status ON mdm_profiles
FOR EACH ROW EXECUTE FUNCTION certsvc_refuse_terminal_exit(
    'refused', 'withdrawn', 'expired', 'cancelled');

CREATE FUNCTION mdm_profiles_guard() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF (NEW.id, NEW.tenant_id, NEW.board_id, NEW.device_id, NEW.seq, NEW.body,
        NEW.signature, NEW.uploaded_by, NEW.uploaded_at)
       IS DISTINCT FROM
       (OLD.id, OLD.tenant_id, OLD.board_id, OLD.device_id, OLD.seq, OLD.body,
        OLD.signature, OLD.uploaded_by, OLD.uploaded_at) THEN
        RAISE EXCEPTION 'an uploaded profile never changes' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.status = 'approved' AND NEW.status NOT IN ('approved', 'withdrawn') THEN
        RAISE EXCEPTION 'an approved profile can only be withdrawn'
            USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER mdm_profiles_guard
BEFORE UPDATE ON mdm_profiles
FOR EACH ROW EXECUTE FUNCTION mdm_profiles_guard();

-- 4. The last report of each board, and one line each time its outcome
--    changed.
CREATE TABLE mdm_reports (
    tenant_id uuid NOT NULL,
    board_id uuid NOT NULL,
    body text NOT NULL CHECK (octet_length(body) <= 32768),
    outcome text NOT NULL,
    received_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, board_id),
    CONSTRAINT mdm_reports_board_tenant_fk FOREIGN KEY (tenant_id, board_id)
        REFERENCES boards(tenant_id, id)
);
CREATE TABLE mdm_report_history (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id uuid NOT NULL,
    board_id uuid NOT NULL,
    outcome text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT mdm_report_history_board_tenant_fk FOREIGN KEY (tenant_id, board_id)
        REFERENCES boards(tenant_id, id)
);
CREATE INDEX mdm_report_history_board_idx ON mdm_report_history (tenant_id, board_id, id);
CREATE TRIGGER mdm_report_history_write_once
BEFORE UPDATE OR DELETE ON mdm_report_history
FOR EACH ROW EXECUTE FUNCTION zt_reject_mutation();
CREATE TRIGGER mdm_report_history_no_truncate
BEFORE TRUNCATE ON mdm_report_history
FOR EACH STATEMENT EXECUTE FUNCTION zt_reject_mutation();

-- 0005: later migrations that add tables must GRANT to certsvc_app
-- explicitly.  Keys are registered by the console command, which runs with
-- the serving login too.
GRANT SELECT, INSERT ON mdm_keys TO certsvc_app;
GRANT UPDATE (replaced_at) ON mdm_keys TO certsvc_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON mdm_boards TO certsvc_app;
GRANT SELECT, INSERT ON mdm_profiles TO certsvc_app;
GRANT UPDATE (status, decided_by, decided_at, refusal_reason, withdrawn_by, withdrawn_at, fetched_at)
    ON mdm_profiles TO certsvc_app;
GRANT SELECT, INSERT, UPDATE ON mdm_reports TO certsvc_app;
GRANT SELECT, INSERT ON mdm_report_history TO certsvc_app;
