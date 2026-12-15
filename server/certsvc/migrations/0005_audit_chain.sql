-- SOC 2 CC7.2 / CC8.1, ISO 27001 A.8.15, HIPAA 164.312(b): per-tenant,
-- hash-chained, append-only audit.  The chain is a DATABASE invariant: a
-- BEFORE INSERT trigger assigns chain_seq, prev_hash, hash and created_at for
-- every insert path (service code, migrations, admin SQL), so no caller can
-- choose its place in the chain.  audit::verify_chain recomputes the same
-- construction independently in Rust (src/audit.rs, README "Audit chain").
--
-- Row hash (v1), all integers big-endian:
--   SHA-256( "certsvc-audit-v1"
--            || tenant_id (16 bytes) || chain_seq (i64) || created_at (i64 unix microseconds)
--            || L(actor) || L(action) || O(certificate_serial) || L(outcome)
--            || SHA-256(details::text) || prev_hash )
--   L(x) = u32 byte length || UTF-8 bytes;  O(NULL) = 0x00, O(x) = 0x01 || L(x)
-- The first row of a tenant links to 32 zero bytes.  details enters as its
-- digest so the CSV export can omit details yet stay externally verifiable.

CREATE FUNCTION audit_entry_hash(
    p_tenant uuid,
    p_seq bigint,
    p_created timestamptz,
    p_actor text,
    p_action text,
    p_serial text,
    p_outcome text,
    p_details jsonb,
    p_prev bytea
) RETURNS bytea
LANGUAGE sql
IMMUTABLE
PARALLEL SAFE
SET search_path = pg_catalog
AS $$
    SELECT sha256(
        convert_to('certsvc-audit-v1', 'UTF8')
        || uuid_send(p_tenant)
        || int8send(p_seq)
        || int8send((extract(epoch FROM p_created) * 1000000)::bigint)
        || int4send(octet_length(convert_to(p_actor, 'UTF8'))) || convert_to(p_actor, 'UTF8')
        || int4send(octet_length(convert_to(p_action, 'UTF8'))) || convert_to(p_action, 'UTF8')
        || CASE
               WHEN p_serial IS NULL THEN '\x00'::bytea
               ELSE '\x01'::bytea
                    || int4send(octet_length(convert_to(p_serial, 'UTF8')))
                    || convert_to(p_serial, 'UTF8')
           END
        || int4send(octet_length(convert_to(p_outcome, 'UTF8'))) || convert_to(p_outcome, 'UTF8')
        || sha256(convert_to(p_details::text, 'UTF8'))
        || p_prev
    )
$$;

-- Backfill: rows written before this migration carried caller-supplied
-- placeholder hashes that nothing could verify.  This is the ONE sanctioned
-- rewrite of audit rows: inside this migration's transaction, with the table
-- exclusively locked, only chain_seq/prev_hash/hash are computed; actor,
-- action, serial, outcome, details and created_at are left byte-for-byte.
ALTER TABLE audit ADD COLUMN chain_seq bigint;

CREATE TABLE audit_heads (
    tenant_id uuid PRIMARY KEY REFERENCES tenants(id),
    seq bigint NOT NULL CHECK (seq >= 0),
    head bytea NOT NULL CHECK (octet_length(head) = 32),
    updated_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE audit DISABLE TRIGGER audit_reject_update_or_delete;

DO $$
DECLARE
    entry record;
    current_tenant uuid := NULL;
    next_seq bigint := 0;
    previous bytea;
    computed bytea;
BEGIN
    FOR entry IN SELECT * FROM audit ORDER BY tenant_id, id LOOP
        IF current_tenant IS DISTINCT FROM entry.tenant_id THEN
            IF current_tenant IS NOT NULL THEN
                INSERT INTO audit_heads (tenant_id, seq, head)
                VALUES (current_tenant, next_seq, previous);
            END IF;
            current_tenant := entry.tenant_id;
            next_seq := 0;
            previous := decode(repeat('00', 32), 'hex');
        END IF;
        next_seq := next_seq + 1;
        computed := audit_entry_hash(
            entry.tenant_id, next_seq, entry.created_at, entry.actor, entry.action,
            entry.certificate_serial, entry.outcome, entry.details, previous
        );
        UPDATE audit
        SET chain_seq = next_seq, prev_hash = previous, hash = computed
        WHERE id = entry.id;
        previous := computed;
    END LOOP;
    IF current_tenant IS NOT NULL THEN
        INSERT INTO audit_heads (tenant_id, seq, head)
        VALUES (current_tenant, next_seq, previous);
    END IF;
END;
$$;

ALTER TABLE audit ENABLE TRIGGER audit_reject_update_or_delete;

ALTER TABLE audit
    ALTER COLUMN chain_seq SET NOT NULL,
    ADD CONSTRAINT audit_chain_seq_positive CHECK (chain_seq > 0),
    ADD CONSTRAINT audit_tenant_chain_seq_unique UNIQUE (tenant_id, chain_seq);

-- The head may only advance one step at a time and never disappears; it is
-- what lets verify_chain detect a truncated tail.
CREATE FUNCTION guard_audit_head() RETURNS trigger
LANGUAGE plpgsql
AS $$
BEGIN
    IF TG_OP = 'UPDATE'
       AND NEW.tenant_id = OLD.tenant_id
       AND NEW.seq = OLD.seq + 1 THEN
        RETURN NEW;
    END IF;
    RAISE EXCEPTION 'audit head may only advance by one appended entry';
END;
$$;

CREATE TRIGGER audit_heads_guard
BEFORE UPDATE OR DELETE ON audit_heads
FOR EACH ROW EXECUTE FUNCTION guard_audit_head();

CREATE TRIGGER audit_heads_reject_truncate
BEFORE TRUNCATE ON audit_heads
FOR EACH STATEMENT EXECUTE FUNCTION reject_audit_mutation();

-- SECURITY DEFINER so a least-privilege role with INSERT on audit (and only
-- SELECT on audit_heads) can append; the head row lock serializes appends per
-- tenant, so chain_seq is gapless under concurrency.  clock_timestamp() keeps
-- created_at in chain order even for long transactions.
CREATE FUNCTION audit_chain_append() RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, public
AS $$
DECLARE
    head_seq bigint;
    head_hash bytea;
BEGIN
    INSERT INTO public.audit_heads (tenant_id, seq, head)
    VALUES (NEW.tenant_id, 0, decode(repeat('00', 32), 'hex'))
    ON CONFLICT (tenant_id) DO NOTHING;
    SELECT seq, head INTO head_seq, head_hash
    FROM public.audit_heads
    WHERE tenant_id = NEW.tenant_id
    FOR UPDATE;
    NEW.chain_seq := head_seq + 1;
    NEW.prev_hash := head_hash;
    NEW.created_at := clock_timestamp();
    NEW.details := COALESCE(NEW.details, '{}'::jsonb);
    NEW.hash := public.audit_entry_hash(
        NEW.tenant_id, NEW.chain_seq, NEW.created_at, NEW.actor, NEW.action,
        NEW.certificate_serial, NEW.outcome, NEW.details, NEW.prev_hash
    );
    UPDATE public.audit_heads
    SET seq = NEW.chain_seq, head = NEW.hash, updated_at = now()
    WHERE tenant_id = NEW.tenant_id;
    RETURN NEW;
END;
$$;

REVOKE ALL ON FUNCTION audit_chain_append() FROM PUBLIC;

CREATE TRIGGER audit_chain_append
BEFORE INSERT ON audit
FOR EACH ROW EXECUTE FUNCTION audit_chain_append();

REVOKE UPDATE, DELETE, TRUNCATE ON audit_heads FROM PUBLIC;

-- Least-privilege application role (cluster-wide, NOLOGIN; a deployment's
-- login role is made a member).  It has no UPDATE/DELETE/TRUNCATE on audit,
-- read-only audit_heads, and, not being the owner, cannot disable or drop the
-- triggers.  Migrations stay with the owner.  Later migrations that add
-- tables must GRANT to certsvc_app explicitly.  Creating the role needs
-- CREATEROLE; without it the migration fails closed and the operator
-- pre-creates the role (README).
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'certsvc_app') THEN
        BEGIN
            CREATE ROLE certsvc_app NOLOGIN;
        EXCEPTION
            WHEN duplicate_object OR unique_violation THEN NULL;
        END;
    END IF;
END;
$$;

GRANT USAGE ON SCHEMA public TO certsvc_app;

DO $$
DECLARE
    table_name text;
BEGIN
    FOR table_name IN
        SELECT tablename FROM pg_tables
        WHERE schemaname = 'public'
          AND tablename NOT IN ('audit', 'audit_heads', '_sqlx_migrations')
    LOOP
        EXECUTE format(
            'GRANT SELECT, INSERT, UPDATE, DELETE ON public.%I TO certsvc_app',
            table_name
        );
    END LOOP;
END;
$$;

GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO certsvc_app;
REVOKE ALL ON audit, audit_heads FROM certsvc_app;
GRANT SELECT, INSERT ON audit TO certsvc_app;
GRANT SELECT ON audit_heads TO certsvc_app;
GRANT SELECT ON _sqlx_migrations TO certsvc_app;

-- Migration 0004 quarantined boards whose serial NXCB cannot encode
-- (is_active = false) without an audit row.  Every board still violating
-- that rule predates 0004 (the constraint refuses new ones), so record one
-- row per such board in its tenant's chain.  The bad serial itself is not
-- copied: only the board id.
INSERT INTO audit (tenant_id, actor, action, outcome, details)
SELECT
    tenant_id,
    'migration:0004',
    'board_quarantined',
    'deactivated',
    jsonb_build_object(
        'board_id', id,
        'reason', 'board_serial is not NXCB-encodable (1-32 printable ASCII bytes)',
        'recorded_by', 'migration 0005'
    )
FROM boards
WHERE NOT is_active
  AND NOT (
      octet_length(board_serial) BETWEEN 1 AND 32
      AND board_serial ~ '^[ -~]+$'
  )
ORDER BY tenant_id, id;
