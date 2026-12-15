-- Production gate I6, part 1: user lifecycle (SOC 2 CC6.1 / CC6.2 / CC6.3,
-- ISO 27001 A.5.16 identity management / A.5.18 access rights, HIPAA
-- 164.308(a)(3)(ii)(C) termination procedures, 164.308(a)(4) information
-- access management).  2026-11-27.
--
-- 1. An account has a STATE instead of an active flag:
--      invited   created by another account (or the console), waiting for
--                its invitee to set a password and enrol TOTP; holds no
--                credentials, so nobody, not even its creator, knows them;
--      active    may sign in;
--      disabled  may not sign in; keeps its credentials when it had any
--                (an account disabled while still invited has none);
--      removed   tombstone: credentials wiped, row and id kept because
--                audit rows and requests reference it (removed_at set).
--    is_active stays as a GENERATED column (state = 'active'), so every
--    existing reader keeps its meaning; nothing can write it any more.
ALTER TABLE users
    ADD COLUMN state text NOT NULL DEFAULT 'active'
        CONSTRAINT users_state_check
        CHECK (state IN ('invited', 'active', 'disabled', 'removed')),
    ADD COLUMN removed_at timestamptz;

UPDATE users SET state = CASE WHEN is_active THEN 'active' ELSE 'disabled' END;

ALTER TABLE users DROP COLUMN is_active;
ALTER TABLE users
    ADD COLUMN is_active boolean GENERATED ALWAYS AS (state = 'active') STORED;

ALTER TABLE users
    ALTER COLUMN password_hash DROP NOT NULL,
    ALTER COLUMN totp_secret DROP NOT NULL,
    -- An active account always has both factors; an invited or removed one
    -- has neither; a disabled one has both or neither (never half).
    ADD CONSTRAINT users_credentials_state_check CHECK (
        (state = 'active' AND password_hash IS NOT NULL AND totp_secret IS NOT NULL)
        OR (state IN ('invited', 'removed') AND password_hash IS NULL AND totp_secret IS NULL)
        OR (state = 'disabled' AND (password_hash IS NULL) = (totp_secret IS NULL))
    ),
    ADD CONSTRAINT users_removed_shape_check CHECK (
        (state = 'removed') = (removed_at IS NOT NULL)
    );

-- 2. Invites.  The token (32 random bytes, base64url) is shown ONCE to the
--    creator, who passes it on out of band; only its SHA-256 is stored, so a
--    database reader cannot enrol anybody.  Single use (used_at, claimed by
--    one conditional UPDATE), 72 h expiry (users::INVITE_TTL), and useless
--    once the account left 'invited'.  purpose 'reset' is the same flow
--    after a two-person credential reset (Task 6).  created_by is NULL when
--    the console created it.  Rows are never deleted.
CREATE TABLE user_invites (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id uuid NOT NULL REFERENCES users(id),
    token_hash bytea NOT NULL CHECK (octet_length(token_hash) = 32),
    purpose text NOT NULL CHECK (purpose IN ('invite', 'reset')),
    created_by uuid REFERENCES users(id),
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    CONSTRAINT user_invites_token_hash_unique UNIQUE (token_hash)
);

CREATE INDEX user_invites_open_idx ON user_invites (user_id) WHERE used_at IS NULL;

-- 0015: no default grants; every grant is stated here.
GRANT SELECT, INSERT, UPDATE ON user_invites TO certsvc_app;
