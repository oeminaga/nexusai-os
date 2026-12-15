//! Startup privilege self-check of the serving login (production gate
//! "serving login"; SOC 2 CC6.1/CC6.3 least privilege, ISO 27001 A.8.2
//! privileged access and A.8.15 log protection, HIPAA 164.312(b) audit
//! controls).
//!
//! The audit chain's append-only guarantee (migration 0005) holds only
//! against a login that cannot switch the triggers off: the table owner (or
//! any member of the owner role, who can `SET ROLE` to it), a superuser, or
//! a login holding UPDATE/DELETE/TRUNCATE/TRIGGER on `audit`/`audit_heads`
//! can rewrite history and leave only the hash chain to notice.  So can the
//! owner of the schema or database (DROP TABLE), the owner of a chain
//! trigger function (CREATE OR REPLACE), and a login with CREATE on the
//! schema (objects outside every reviewed grant) — review round 1 — and a
//! login that may `SET session_replication_role` (final review S-1:
//! `replica` skips ordinary triggers; PostgreSQL 15+).  The
//! service therefore checks its OWN login at startup: `CERTSVC_ENV=prod`
//! refuses to serve on any violation, dev/test print a warning line.
//! The report names the login role only (no URL, no password).

use std::fmt;

use sqlx::{PgPool, Row};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    /// `rolsuper`: bypasses every privilege and trigger guard.
    Superuser,
    /// `rolbypassrls`: row-level security does not apply.
    BypassRls,
    /// `rolcreaterole`: can create or grant itself further roles.
    CreateRole,
    /// Owns `audit` or `audit_heads`, directly or by role membership.
    OwnsAuditTable,
    /// Owns (or is a member of the owner of) the schema holding the audit
    /// tables or the current database: DROP TABLE is allowed to the schema
    /// owner, and on PostgreSQL 15+ `public` belongs to pg_database_owner,
    /// i.e. the database owner (review round 1).
    OwnsSchemaOrDatabase,
    /// Owns (or is a member of the owner of) one of the chain functions
    /// `audit_chain_append`, `audit_entry_hash`, `reject_audit_mutation`,
    /// `guard_audit_head`: `CREATE OR REPLACE` could turn them into no-ops.
    OwnsAuditFunction,
    /// Holds UPDATE, DELETE or TRUNCATE on `audit` or `audit_heads`.
    CanMutateAudit,
    /// Holds TRIGGER on, or owns, `audit` or `audit_heads` (`ALTER TABLE
    /// ... DISABLE TRIGGER` needs ownership, CREATE TRIGGER the privilege).
    CanAlterTriggers,
    /// Holds CREATE on schema `public`: could add objects (tables, functions)
    /// outside every reviewed grant.
    CanCreateInSchema,
    /// Not a member of `certsvc_app`, the role every grant is made to.
    NotMemberOfApp,
    /// May `SET session_replication_role` (PostgreSQL 15+ `GRANT SET ON
    /// PARAMETER`, final review S-1): `replica` silences every ordinary
    /// trigger of the session, the audit chain's append and mutation guards
    /// and the account guards (last admin, write-once invites) included.
    CanSetReplicationRole,
}

impl fmt::Display for Violation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Superuser => "superuser",
            Self::BypassRls => "bypassrls",
            Self::CreateRole => "createrole",
            Self::OwnsAuditTable => "owns_audit_table",
            Self::OwnsSchemaOrDatabase => "owns_schema_or_database",
            Self::OwnsAuditFunction => "owns_audit_function",
            Self::CanCreateInSchema => "can_create_in_schema",
            Self::CanMutateAudit => "can_mutate_audit",
            Self::CanAlterTriggers => "can_alter_triggers",
            Self::NotMemberOfApp => "not_member_of_certsvc_app",
            Self::CanSetReplicationRole => "can_set_session_replication_role",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivilegeReport {
    /// `current_user` of the checked connection (a role name, no secret).
    pub login: String,
    pub violations: Vec<Violation>,
}

impl PrivilegeReport {
    /// Comma-separated violation codes (empty when clean).
    pub fn violation_list(&self) -> String {
        self.violations
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// One statement over the catalogs for `current_user`.  Missing tables or
/// functions, or a missing `certsvc_app` role, read as "no privilege" (NULL →
/// false) instead of an error, so an unmigrated database reaches the schema
/// version check with its clearer message.
const CHECK: &str = "
WITH t AS (
    SELECT c.oid, c.relowner
    FROM pg_class c
    WHERE c.oid IN (to_regclass('public.audit'), to_regclass('public.audit_heads'))
)
SELECT r.rolname::text AS login,
       r.rolsuper AS superuser,
       r.rolbypassrls AS bypassrls,
       r.rolcreaterole AS createrole,
       COALESCE((SELECT bool_or(pg_has_role(current_user, t.relowner, 'MEMBER')) FROM t), false)
           AS owns_audit,
       COALESCE((SELECT bool_or(pg_has_role(current_user, n.nspowner, 'MEMBER'))
                 FROM pg_namespace n
                 WHERE n.oid IN (SELECT c.relnamespace FROM pg_class c
                                 WHERE c.oid IN (SELECT oid FROM t))), false)
           OR (SELECT pg_has_role(current_user, d.datdba, 'MEMBER')
               FROM pg_database d WHERE d.datname = current_database())
           AS owns_schema_or_database,
       COALESCE((SELECT bool_or(pg_has_role(current_user, p.proowner, 'MEMBER'))
                 FROM pg_proc p JOIN pg_namespace pn ON pn.oid = p.pronamespace
                 WHERE pn.nspname = 'public'
                   AND p.proname IN ('audit_chain_append', 'audit_entry_hash',
                                     'reject_audit_mutation', 'guard_audit_head')), false)
           AS owns_audit_function,
       has_schema_privilege(current_user, 'public', 'CREATE') AS can_create_in_schema,
       COALESCE((SELECT bool_or(has_table_privilege(current_user, t.oid, 'UPDATE')
                             OR has_table_privilege(current_user, t.oid, 'DELETE')
                             OR has_table_privilege(current_user, t.oid, 'TRUNCATE')) FROM t), false)
           AS can_mutate,
       COALESCE((SELECT bool_or(has_table_privilege(current_user, t.oid, 'TRIGGER')) FROM t), false)
           AS can_trigger,
       CASE WHEN EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'certsvc_app')
            THEN pg_has_role(current_user, 'certsvc_app', 'MEMBER')
            ELSE false END AS app_member,
       has_parameter_privilege(current_user, 'session_replication_role', 'SET')
           AS can_set_replication_role
FROM pg_roles r
WHERE r.rolname = current_user";

pub async fn check(pool: &PgPool) -> Result<PrivilegeReport, sqlx::Error> {
    let row = sqlx::query(CHECK).fetch_one(pool).await?;
    let owns: bool = row.try_get("owns_audit")?;
    let mut violations = Vec::new();
    for (flag, violation) in [
        (row.try_get::<bool, _>("superuser")?, Violation::Superuser),
        (row.try_get("bypassrls")?, Violation::BypassRls),
        (row.try_get("createrole")?, Violation::CreateRole),
        (owns, Violation::OwnsAuditTable),
        (
            row.try_get("owns_schema_or_database")?,
            Violation::OwnsSchemaOrDatabase,
        ),
        (
            row.try_get("owns_audit_function")?,
            Violation::OwnsAuditFunction,
        ),
        (row.try_get("can_mutate")?, Violation::CanMutateAudit),
        (
            owns || row.try_get::<bool, _>("can_trigger")?,
            Violation::CanAlterTriggers,
        ),
        (
            row.try_get("can_create_in_schema")?,
            Violation::CanCreateInSchema,
        ),
        (
            !row.try_get::<bool, _>("app_member")?,
            Violation::NotMemberOfApp,
        ),
        (
            row.try_get("can_set_replication_role")?,
            Violation::CanSetReplicationRole,
        ),
    ] {
        if flag {
            violations.push(violation);
        }
    }
    Ok(PrivilegeReport {
        login: row.try_get("login")?,
        violations,
    })
}
