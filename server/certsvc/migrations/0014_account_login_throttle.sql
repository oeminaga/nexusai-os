-- SOC 2 CC6.1, HIPAA 164.312(d), OWASP ASVS V2.2 (final-fix2 review N-1,
-- final-fix3 review F-2 and m-1, 2026-11-26): the per-account sign-in
-- limit is durable and does not reveal whether an address has an account.
--
-- One row per NORMALISED E-MAIL ADDRESS, known or unknown, keyed by
-- HMAC-SHA-256(server key, address) (`auth::account_key`; the plain address
-- is never stored).  auth::login upserts it with ONE statement for EVERY
-- attempt, before argon2, so known and unknown addresses do the same
-- database work and an unknown address locks exactly like a known one.  A
-- fully successful sign-in (password AND TOTP) deletes the row.  The window
-- runs on the DATABASE clock (statement_timestamp()), so instances with
-- skewed clocks agree.  Expired rows are pruned by the scheduler
-- (auth::prune_login_throttle).  failures counts attempts in the window
-- that started at window_started_at; lockout_until is informational.
CREATE TABLE login_throttle (
    email_key bytea PRIMARY KEY CHECK (octet_length(email_key) = 32),
    failures integer NOT NULL CHECK (failures >= 0),
    window_started_at timestamptz NOT NULL,
    lockout_until timestamptz
);

CREATE INDEX login_throttle_window_idx ON login_throttle (window_started_at);

-- 0005: later migrations that add tables must GRANT to certsvc_app.
GRANT SELECT, INSERT, UPDATE, DELETE ON login_throttle TO certsvc_app;
