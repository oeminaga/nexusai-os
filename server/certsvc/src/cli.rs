//! Command-line parsing of the `certsvc` binary, the console's account
//! commands (`certsvc user ...`, production gate I6 part 3) and its reader
//! of the system audit chain (`certsvc audit ... --system`, final review
//! I-3).
//!
//! The console is the only place that acts as `users::Actor::Console` or
//! calls `users::break_glass_reset`: server access is its second factor of
//! control (ruling 3).  No HTTP route reaches either (tests/users_portal.rs
//! `console_powers_stay_in_the_cli`).

use std::{error::Error, fmt, io::Write};

use sqlx::PgPool;

use crate::{
    audit::{self, ChainStatus, SYSTEM_SCOPE},
    mdm_admin::{self, SiteKey},
    model::Role,
    portal,
    users::{self, Actor},
};

pub const USAGE: &str = "usage: certsvc [migrate | openbao-provision | issuer register <tenant-uuid> <shared|sub-ca> | bootstrap --dev | dev-issuer --dev <tenant-uuid> <shared|sub-ca> | signer-public-keys <out-prefix> | user create-operator <email> | user reset <email> --break-glass | user list | mdm-key register <tenant-uuid> <ed25519-hex> <mldsa65-public-key-file> | audit verify --system | audit export --system <out.csv>]";

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Serve,
    /// Applies the embedded migrations with the owner login
    /// (`CERTSVC_MIGRATE_DATABASE_URL`) and exits; the prod serve path never
    /// migrates (production gate "serving login").
    Migrate,
    Bootstrap,
    /// Dev only: creates the disposable OpenBao PKI mounts/roles for a tenant.
    DevIssuer(uuid::Uuid, String),
    /// Creates the bundle signer's OpenBao mounts, keys and wrapped seed with
    /// the privileged `CERTSVC_OPENBAO_PROVISION_TOKEN` and exits (ruling 1:
    /// the serving process never creates them under the production checks).
    OpenBaoProvision,
    /// Records an issuer the administrator created in OpenBao under the
    /// production names (`pki-shared` / `pki-tenant/<uuid>`), audited
    /// `issuer_registered`; creates nothing in OpenBao.
    IssuerRegister(uuid::Uuid, String),
    /// Writes `<prefix>.ed25519.pub` and `<prefix>.mldsa65.pub` of the
    /// configured bundle signer (public halves only) for the offline ceremony.
    SignerPublicKeys(String),
    /// `certsvc user ...` on the server console.
    User(UserCommand),
    /// `certsvc audit ... --system` on the server console.
    Audit(AuditCommand),
    /// Registers the PUBLIC halves of a hospital's device management key
    /// (`nxmdm 2`); the hospital keeps the private ones.  A key before it is
    /// replaced.
    MdmKey {
        tenant: uuid::Uuid,
        ed25519: [u8; 32],
        mldsa65_file: String,
    },
}

/// The console's reader of the SYSTEM audit chain (final review I-3): the
/// chain of operator accounts, console overrides, break-glass resets and
/// issuer registrations, which no tenant admin can read.  Both verbs use
/// the library's tenant verify/export with `audit::SYSTEM_SCOPE` (the same
/// formula-safe CSV) and run as the serving login.
#[derive(Debug, PartialEq, Eq)]
pub enum AuditCommand {
    /// Verifies the system chain and prints one line.
    VerifySystem,
    /// Writes the system chain as CSV (with chain head) to a new file and
    /// prints the verification line.  Audited `audit_exported` (actor
    /// `console`) on the system chain before the file is built.
    ExportSystem(String),
}

/// The console's account commands.  `Debug` never prints the address.
#[derive(PartialEq, Eq)]
pub enum UserCommand {
    /// Invites an operator and prints the invite token once (the first
    /// operator, a second one while one is active; an audited console
    /// override once two or more are active).
    CreateOperator(String),
    /// Break-glass reset of the account of an address: prints a fresh
    /// invite token once, audited `user_break_glass_reset` on the account's
    /// chain and the system chain, banner until another user acknowledges.
    BreakGlassReset(String),
    /// Every account: id, role, state, tenant id, address (console only).
    List,
}

impl fmt::Debug for UserCommand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::CreateOperator(_) => "CreateOperator(<redacted>)",
            Self::BreakGlassReset(_) => "BreakGlassReset(<redacted>)",
            Self::List => "List",
        })
    }
}

/// Parses the arguments after the program name.  The error is the usage
/// line (or the tenant id parse error); it never echoes other arguments.
pub fn parse(arguments: &[String]) -> Result<Command, String> {
    match arguments {
        [] => Ok(Command::Serve),
        [command] if command == "migrate" => Ok(Command::Migrate),
        [command] if command == "openbao-provision" => Ok(Command::OpenBaoProvision),
        [command, action, tenant, selection]
            if command == "issuer"
                && action == "register"
                && matches!(selection.as_str(), "shared" | "sub-ca") =>
        {
            let tenant = uuid::Uuid::parse_str(tenant).map_err(|error| error.to_string())?;
            Ok(Command::IssuerRegister(tenant, selection.clone()))
        }
        [command, flag] if command == "bootstrap" && flag == "--dev" => Ok(Command::Bootstrap),
        [command, flag, tenant, selection] if command == "dev-issuer" && flag == "--dev" => {
            let tenant = uuid::Uuid::parse_str(tenant).map_err(|error| error.to_string())?;
            Ok(Command::DevIssuer(tenant, selection.clone()))
        }
        [command, prefix] if command == "signer-public-keys" => {
            Ok(Command::SignerPublicKeys(prefix.clone()))
        }
        [command, action, email] if command == "user" && action == "create-operator" => {
            Ok(Command::User(UserCommand::CreateOperator(email.clone())))
        }
        [command, action, email, flag]
            if command == "user" && action == "reset" && flag == "--break-glass" =>
        {
            Ok(Command::User(UserCommand::BreakGlassReset(email.clone())))
        }
        [command, action] if command == "user" && action == "list" => {
            Ok(Command::User(UserCommand::List))
        }
        [command, action, flag]
            if command == "audit" && action == "verify" && flag == "--system" =>
        {
            Ok(Command::Audit(AuditCommand::VerifySystem))
        }
        [command, action, flag, out]
            if command == "audit" && action == "export" && flag == "--system" =>
        {
            Ok(Command::Audit(AuditCommand::ExportSystem(out.clone())))
        }
        [command, action, tenant, ed25519, file]
            if command == "mdm-key" && action == "register" =>
        {
            Ok(Command::MdmKey {
                tenant: uuid::Uuid::parse_str(tenant).map_err(|error| error.to_string())?,
                ed25519: key_from_hex(ed25519)
                    .ok_or("the Ed25519 public key is 64 hexadecimal digits")?,
                mldsa65_file: file.clone(),
            })
        }
        _ => Err(USAGE.to_owned()),
    }
}

fn key_from_hex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * index..2 * index + 2], 16).ok()?;
    }
    Some(key)
}

/// `certsvc mdm-key register`: reads the ML-DSA-65 public key (the raw 1952
/// bytes in the file the hospital's key tool wrote) and registers both
/// halves.  Prints a fingerprint to compare with the hospital by phone.
pub async fn run_mdm_key(
    pool: &PgPool,
    tenant: uuid::Uuid,
    ed25519: [u8; 32],
    mldsa65_file: &str,
    out: &mut dyn Write,
) -> Result<(), Box<dyn Error>> {
    let mldsa65: [u8; 1952] = std::fs::read(mldsa65_file)
        .map_err(|error| format!("mdm-key: cannot read the ML-DSA-65 key file: {error}"))?
        .try_into()
        .map_err(|_| "mdm-key: an ML-DSA-65 public key file has exactly 1952 bytes")?;
    let key = SiteKey { ed25519, mldsa65 };
    let scope = crate::model::TenantScope::new(tenant);
    let replaced = mdm_admin::register_key(pool, scope, &key, "console").await?;
    writeln!(
        out,
        "management key registered; fingerprint {}",
        key.fingerprint()
    )?;
    writeln!(
        out,
        "compare it with the hospital before anybody uploads a profile"
    )?;
    if replaced {
        writeln!(
            out,
            "notice: it replaces an older key; a profile signed with that one and not yet \
             approved can no longer be approved"
        )?;
    }
    Ok(())
}

/// Runs a console account command against `pool` (the SERVING login: the
/// library needs nothing beyond `certsvc_app`), writing to `out` (stdout in
/// main.rs).  A token is printed once, on its own line `invite token: ...`;
/// nothing secret goes anywhere else.  Errors carry no address.
pub async fn run_user(
    pool: &PgPool,
    command: &UserCommand,
    out: &mut dyn Write,
) -> Result<(), Box<dyn Error>> {
    match command {
        UserCommand::CreateOperator(email) => {
            let (user_id, token) =
                users::create_user(pool, &Actor::Console, None, email, Role::Operator).await?;
            // Ruling 3: with two or more active operators the library
            // recorded this as a console override (audit row + marker).
            let overridden = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM break_glass_events \
                     WHERE target_user = $1 AND kind = 'console_override')",
            )
            .bind(user_id)
            .fetch_one(pool)
            .await?;
            writeln!(out, "operator {user_id} invited (expires in 72 hours)")?;
            writeln!(out, "invite token: {}", token.as_str())?;
            writeln!(
                out,
                "hand the token over out of band; the invitee enrols at /portal/invite"
            )?;
            if overridden {
                writeln!(
                    out,
                    "notice: two or more operators are active, so this was recorded as a console \
                     override (audit user_console_override); the operators page shows it until \
                     another operator acknowledges it"
                )?;
            }
        }
        UserCommand::BreakGlassReset(email) => {
            let token = users::break_glass_reset(pool, email).await?;
            writeln!(
                out,
                "credentials reset; sessions ended (expires in 72 hours)"
            )?;
            writeln!(out, "invite token: {}", token.as_str())?;
            writeln!(
                out,
                "notice: recorded as break-glass (audit user_break_glass_reset on the account's \
                 chain and the system chain); a banner shows until another user acknowledges it"
            )?;
        }
        UserCommand::List => {
            writeln!(out, "id\trole\tstate\ttenant_id\temail")?;
            let mut accounts = users::list_operators(pool).await?;
            for tenant in portal::list_tenants(pool).await? {
                accounts.extend(
                    users::list_users(pool, crate::model::TenantScope::new(tenant.id)).await?,
                );
            }
            for account in accounts {
                writeln!(
                    out,
                    "{}\t{}\t{}\t{}\t{}",
                    account.id,
                    account.role.as_str(),
                    account.state.as_str(),
                    account
                        .tenant_id
                        .map_or_else(|| "-".to_owned(), |id| id.to_string()),
                    account.email
                )?;
            }
        }
    }
    Ok(())
}

/// The one line `certsvc audit ... --system` prints: `audit: system chain
/// ok rows=<n> head=<hex>`, or the first broken position.  Ids, counts and
/// hashes only.
fn system_chain_line(status: &ChainStatus) -> String {
    match status {
        ChainStatus::Valid(head) => {
            let hex = head
                .hash
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            format!("audit: system chain ok rows={} head={hex}", head.seq)
        }
        ChainStatus::Broken { at_seq, reason } => {
            format!("audit: system chain broken at {at_seq}: {reason}")
        }
    }
}

/// Runs a console audit command against `pool` (the serving login: reading
/// and appending to the chain is all it needs), writing to `out`.  A broken
/// chain is an error (non-zero exit) after its line is printed.  The export
/// file is created new (an existing file is never overwritten) with mode
/// 0600 on Unix: it carries actors and actions of the platform's operators.
pub async fn run_audit(
    pool: &PgPool,
    command: &AuditCommand,
    out: &mut dyn Write,
) -> Result<(), Box<dyn Error>> {
    if let AuditCommand::ExportSystem(path) = command {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(path)
            .map_err(|error| format!("audit export: cannot create the output file: {error}"))?;
        // HIPAA 164.312(b): the export is itself recorded, before the file
        // is built, so it appears in what it exports (as the tenant route).
        audit::record(pool, SYSTEM_SCOPE, "console", "audit_exported", None, "ok").await?;
        let csv = audit::export_csv(pool, SYSTEM_SCOPE).await?;
        file.write_all(csv.as_bytes())?;
        file.sync_all()?;
    }
    let status = audit::verify(pool, SYSTEM_SCOPE).await?;
    writeln!(out, "{}", system_chain_line(&status))?;
    if status.is_valid() {
        Ok(())
    } else {
        Err("the system audit chain is broken".into())
    }
}

#[cfg(test)]
mod tests {
    use super::{parse, AuditCommand, Command, USAGE};

    fn arguments(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn commands_parse() {
        assert_eq!(parse(&[]), Ok(Command::Serve));
        assert_eq!(parse(&arguments(&["migrate"])), Ok(Command::Migrate));
        assert_eq!(
            parse(&arguments(&["bootstrap", "--dev"])),
            Ok(Command::Bootstrap)
        );
        let tenant = uuid::Uuid::new_v4();
        assert_eq!(
            parse(&arguments(&[
                "dev-issuer",
                "--dev",
                &tenant.to_string(),
                "shared"
            ])),
            Ok(Command::DevIssuer(tenant, "shared".to_owned()))
        );
        assert_eq!(
            parse(&arguments(&["signer-public-keys", "out/signer"])),
            Ok(Command::SignerPublicKeys("out/signer".to_owned()))
        );
        assert_eq!(
            parse(&arguments(&["openbao-provision"])),
            Ok(Command::OpenBaoProvision)
        );
        for selection in ["shared", "sub-ca"] {
            assert_eq!(
                parse(&arguments(&[
                    "issuer",
                    "register",
                    &tenant.to_string(),
                    selection
                ])),
                Ok(Command::IssuerRegister(tenant, selection.to_owned()))
            );
        }
        for refused in [
            &["openbao-provision", "--dev"][..],
            &["issuer", "register", "not-a-uuid", "shared"],
            &[
                "issuer",
                "register",
                "00000000-0000-0000-0000-000000000001",
                "other",
            ],
            &[
                "issuer",
                "add",
                "00000000-0000-0000-0000-000000000001",
                "shared",
            ],
            &["migrate", "--dev"],
            &["bootstrap"],
            &["serve"],
            &["dev-issuer", "--dev", "not-a-uuid", "shared"],
        ] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
        assert_eq!(parse(&arguments(&["serve"])), Err(USAGE.to_owned()));
    }

    #[test]
    fn mdm_key_command_parses() {
        let tenant = uuid::Uuid::new_v4();
        let id = tenant.to_string();
        let good = "0A".repeat(32);
        assert_eq!(
            parse(&arguments(&["mdm-key", "register", &id, &good, "pq.pub"])),
            Ok(Command::MdmKey {
                tenant,
                ed25519: [10; 32],
                mldsa65_file: "pq.pub".to_owned()
            })
        );
        for bad in ["0A", &"0G".repeat(32), &"é".repeat(32)] {
            assert!(parse(&arguments(&["mdm-key", "register", &id, bad, "pq.pub"])).is_err());
        }
        assert!(parse(&arguments(&["mdm-key", "register", "x", &good, "pq.pub"])).is_err());
        assert!(parse(&arguments(&["mdm-key", "register", &id, &good])).is_err());
    }

    #[test]
    fn audit_commands_parse() {
        assert_eq!(
            parse(&arguments(&["audit", "verify", "--system"])),
            Ok(Command::Audit(AuditCommand::VerifySystem))
        );
        assert_eq!(
            parse(&arguments(&[
                "audit",
                "export",
                "--system",
                "out/system.csv"
            ])),
            Ok(Command::Audit(AuditCommand::ExportSystem(
                "out/system.csv".to_owned()
            )))
        );
        for refused in [
            &["audit", "verify"][..],
            &["audit", "export", "--system"],
            &["audit", "export", "out.csv"],
            &["audit", "verify", "--tenant"],
            &["audit", "verify", "--system", "extra"],
            &["audit"],
        ] {
            assert_eq!(
                parse(&arguments(refused)),
                Err(USAGE.to_owned()),
                "{refused:?}"
            );
        }
        assert!(USAGE.contains("audit verify --system"));
        assert!(USAGE.contains("audit export --system <out.csv>"));
    }
}
