use std::{
    collections::HashMap,
    env, fmt,
    net::IpAddr,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rand::{rngs::OsRng, RngCore};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use time::{Duration, OffsetDateTime};
use tokio::sync::Semaphore;
use totp_rs::{Algorithm, Secret, TOTP};
use uuid::Uuid;

use crate::{
    config::Environment,
    model::{Role, TenantScope},
};

pub const SESSION_IDLE_SECONDS: i64 = 30 * 60;
pub const SESSION_ABSOLUTE_SECONDS: i64 = 8 * 60 * 60;
const LOGIN_WINDOW_SECONDS: i64 = 5 * 60;
/// Sign-in attempts per ADDRESS per window, counted durably in the database
/// (migration 0014, `claim_attempt`).  This is what protects an
/// account.
const LOGIN_FAILURE_LIMIT: i32 = 5;
/// Failed sign-ins per SOURCE (an IPv4 address or an IPv6 /64) per window.
/// Flood damping only: the account limit above protects accounts.
const SOURCE_FAILURE_LIMIT: u32 = 30;
/// Concurrent sign-ins from one source.
const SOURCE_IN_FLIGHT_LIMIT: u32 = 6;
/// Failed sign-ins per IPv6 /48 per window before the /48 is "hot".  A hot
/// /48 is CAPPED: only its known-good sources may still try.
const PREFIX_FAILURE_LIMIT: u32 = 300;
/// Concurrent sign-ins from one IPv6 /48.
const PREFIX_IN_FLIGHT_LIMIT: u32 = 12;
/// Exact entries per source table (sources, prefixes).
const MAX_TRACKED_LOGIN_KEYS: usize = 4096;
/// Fallback buckets per source table, for keys a full table cannot track.
const FALLBACK_BUCKETS: usize = 1024;
/// Sign-ins running at once, all sources together; the per-source and
/// per-/48 caps keep one client from holding them all.
const MAX_GLOBAL_IN_FLIGHT: usize = 32;
/// IPv6 /64 sources that completed a sign-in recently: admitted inside a
/// hot /48.  Bounded; the oldest is dropped when full.
const KNOWN_GOOD_SOURCES: usize = 1024;
/// Entries one IPv6 /48 may hold in the source table and in the known-good
/// set (final-fix3 review, automated finding and m-2): one prefix cannot
/// fill either.  Further /64s of that /48 share fallback buckets.
const ENTRIES_PER_PREFIX: usize = 64;
const KNOWN_GOOD_SECONDS: i64 = 30 * 86_400;
/// argon2 verifications running at once on the blocking pool (each takes
/// about 19 MiB and tens of milliseconds); the rest wait for a permit
/// instead of occupying the async workers that also serve the board
/// listener and the scheduler.
const MAX_CONCURRENT_HASHES: usize = 4;

#[derive(Clone)]
pub struct AuthenticatedUser {
    pub id: Uuid,
    pub tenant_id: Option<Uuid>,
    pub email: String,
    pub role: Role,
    pub(crate) token_hash: Vec<u8>,
    pub(crate) csrf_hash: Vec<u8>,
}

impl AuthenticatedUser {
    pub fn tenant_scope(&self) -> Option<TenantScope> {
        self.tenant_id.map(TenantScope::new)
    }
}

pub struct IssuedSession {
    pub token: String,
    pub csrf_token: String,
    pub user: AuthenticatedUser,
}

#[derive(Debug)]
pub enum LoginError {
    Invalid,
    RateLimited,
    Database(sqlx::Error),
}

#[derive(Debug, Default, Clone)]
struct AttemptWindow {
    started_at: i64,
    failures: u32,
    in_flight: u32,
}

impl AttemptWindow {
    fn expired(&self, now: i64) -> bool {
        now.saturating_sub(self.started_at) >= LOGIN_WINDOW_SECONDS
    }

    /// Starts a new window once the old one ran out (keeping the in-flight
    /// count, so a window never refuses for ever).
    fn refresh(&mut self, now: i64) {
        if self.expired(now) {
            self.started_at = now;
            self.failures = 0;
        }
    }

    fn admits(&self, failure_limit: u32, in_flight_limit: u32) -> bool {
        self.failures < failure_limit
            && self.failures.saturating_add(self.in_flight) < failure_limit
            && self.in_flight < in_flight_limit
    }
}

/// Where one attempt is counted in one table.
#[derive(Debug, Clone)]
enum Slot {
    Entry(String),
    /// Fallback bucket index (the table was full).
    Bucket(usize),
}

/// What `Table::plan` decided for one key.
#[derive(Debug)]
struct Plan {
    slot: Slot,
    /// Failures a NEW entry starts with (its bucket's count).
    seed: u32,
}

/// One source dimension: exact entries for up to `MAX_TRACKED_LOGIN_KEYS`
/// keys plus `FALLBACK_BUCKETS` shared buckets (keyed hash with a random
/// per-process key, so collisions cannot be engineered).  There is NO
/// eviction (final-fix2 review N-1): an entry leaves only when its window
/// has expired and nothing is in flight, or when it is empty.  A key without
/// an entry always consults its bucket first: a bucket at the limit refuses,
/// a new entry starts from the bucket's count, and when the table is full
/// the key is counted in the bucket itself.  A collision only shares a
/// counter, which can only make the limit stricter.
#[derive(Debug)]
struct Table {
    entries: HashMap<String, AttemptWindow>,
    buckets: Vec<AttemptWindow>,
    in_flight_limit: u32,
    /// Domain-separation byte of this table's bucket hash.
    domain: u8,
}

impl Table {
    fn new(in_flight_limit: u32, domain: u8) -> Self {
        Self {
            entries: HashMap::new(),
            buckets: vec![AttemptWindow::default(); FALLBACK_BUCKETS],
            in_flight_limit,
            domain,
        }
    }

    fn prune(&mut self, now: i64) {
        self.entries
            .retain(|_, window| window.in_flight > 0 || !window.expired(now));
        for window in self.entries.values_mut().chain(self.buckets.iter_mut()) {
            window.refresh(now);
        }
    }

    fn bucket(&self, hash_key: &[u8; 32], key: &str) -> usize {
        let digest = Sha256::new()
            .chain_update(hash_key)
            .chain_update([self.domain])
            .chain_update(key.as_bytes())
            .finalize();
        let mut index = [0_u8; 8];
        index.copy_from_slice(&digest[..8]);
        usize::try_from(u64::from_le_bytes(index) % FALLBACK_BUCKETS as u64).unwrap_or(0)
    }

    fn window(&self, hash_key: &[u8; 32], key: &str) -> &AttemptWindow {
        self.entries
            .get(key)
            .unwrap_or_else(|| &self.buckets[self.bucket(hash_key, key)])
    }

    /// Plans where `key` is counted, or `RateLimited` when that counter is
    /// at `failure_limit` (or at the in-flight limit).
    fn plan(
        &self,
        hash_key: &[u8; 32],
        key: &str,
        failure_limit: u32,
        allow_entry: bool,
    ) -> Result<Plan, LoginError> {
        if let Some(window) = self.entries.get(key) {
            return if window.admits(failure_limit, self.in_flight_limit) {
                Ok(Plan {
                    slot: Slot::Entry(key.to_owned()),
                    seed: 0,
                })
            } else {
                Err(LoginError::RateLimited)
            };
        }
        let index = self.bucket(hash_key, key);
        let bucket = &self.buckets[index];
        if bucket.failures >= failure_limit {
            return Err(LoginError::RateLimited);
        }
        if allow_entry && self.entries.len() < MAX_TRACKED_LOGIN_KEYS {
            return Ok(Plan {
                slot: Slot::Entry(key.to_owned()),
                seed: bucket.failures,
            });
        }
        if bucket.admits(failure_limit, self.in_flight_limit) {
            Ok(Plan {
                slot: Slot::Bucket(index),
                seed: 0,
            })
        } else {
            Err(LoginError::RateLimited)
        }
    }

    fn reserve(&mut self, plan: Plan, now: i64) -> Slot {
        let seed = plan.seed;
        let window = match &plan.slot {
            Slot::Entry(key) => self
                .entries
                .entry(key.clone())
                .or_insert_with(|| AttemptWindow {
                    started_at: now,
                    failures: seed,
                    in_flight: 0,
                }),
            Slot::Bucket(index) => &mut self.buckets[*index],
        };
        window.in_flight += 1;
        plan.slot
    }

    /// Ends one in-flight attempt; `failed` adds a failure.  A source is
    /// never reset by a success (a client with one valid account cannot
    /// launder its failures).
    fn settle(&mut self, slot: &Slot, failed: bool) {
        let (window, entry) = match slot {
            Slot::Entry(key) => match self.entries.get_mut(key) {
                Some(window) => (window, Some(key)),
                None => return,
            },
            Slot::Bucket(index) => (&mut self.buckets[*index], None),
        };
        window.in_flight = window.in_flight.saturating_sub(1);
        if failed {
            window.failures = window.failures.saturating_add(1);
        }
        let empty = window.in_flight == 0 && window.failures == 0;
        if let (true, Some(key)) = (empty, entry) {
            let key = key.clone();
            self.entries.remove(&key);
        }
    }
}

#[derive(Debug)]
struct Attempts {
    hash_key: [u8; 32],
    sources: Table,
    prefixes: Table,
    /// Source key -> time of its last successful sign-in.
    known_good: HashMap<String, i64>,
    in_flight: usize,
}

impl Default for Attempts {
    fn default() -> Self {
        let mut hash_key = [0_u8; 32];
        OsRng.fill_bytes(&mut hash_key);
        Self {
            hash_key,
            sources: Table::new(SOURCE_IN_FLIGHT_LIMIT, b's'),
            prefixes: Table::new(PREFIX_IN_FLIGHT_LIMIT, b'p'),
            known_good: HashMap::new(),
            in_flight: 0,
        }
    }
}

/// Sign-in throttling (final ruling after four review rounds, 2026-11-26).
///
/// What protects an ACCOUNT is the durable per-account limit on the user
/// table (`claim_attempt`, migration 0014): `LOGIN_FAILURE_LIMIT`
/// attempts per 5-minute window, one atomic UPDATE before argon2, reset by
/// a fully successful sign-in.  It cannot be evicted and survives restarts.
///
/// This in-memory limiter is best-effort FLOOD DAMPING by client source:
/// - per source (`source_key`: IPv4 address or IPv6 /64):
///   `SOURCE_FAILURE_LIMIT` failures and `SOURCE_IN_FLIGHT_LIMIT` attempts in
///   flight per window;
/// - per IPv6 /48 (`prefix_key`): `PREFIX_IN_FLIGHT_LIMIT` in flight; past
///   `PREFIX_FAILURE_LIMIT` failures the /48 is hot and refuses every source
///   except a known-good one (a sign-in from it succeeded within
///   `KNOWN_GOOD_SECONDS`; a bounded table);
/// - `MAX_GLOBAL_IN_FLIGHT` attempts at once, all sources together.
///
/// It does not replace volumetric or unauthenticated flood protection at
/// the reverse proxy.  Memory: at most `MAX_TRACKED_LOGIN_KEYS` entries plus
/// `FALLBACK_BUCKETS` buckets per table and `KNOWN_GOOD_SOURCES` entries.
pub struct LoginRateLimiter {
    attempts: Mutex<Attempts>,
    /// Key of the durable per-address counter (`account_key`).
    account_key: [u8; 32],
}

/// The key is redacted (merge-gate M-5).
impl fmt::Debug for LoginRateLimiter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LoginRateLimiter")
            .field("account_key", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl Default for LoginRateLimiter {
    fn default() -> Self {
        Self::with_account_key(DEV_ACCOUNT_KEY)
    }
}

/// The per-source rate-limit key of a client address: the address for IPv4
/// (and IPv4-mapped IPv6), the /64 for IPv6 (one host or LAN).
pub fn source_key(address: IpAddr) -> String {
    match address {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => v4.to_string(),
            None => {
                let segments = v6.segments();
                format!(
                    "{:x}:{:x}:{:x}:{:x}::/64",
                    segments[0], segments[1], segments[2], segments[3]
                )
            }
        },
    }
}

/// The /48 aggregate of an IPv6 source key (`None` for IPv4 or a key that
/// is not a /64).
fn prefix_key(source: &str) -> Option<String> {
    let rest = source.strip_suffix("::/64")?;
    let mut segments = rest.split(':');
    let (a, b, c) = (segments.next()?, segments.next()?, segments.next()?);
    Some(format!("{a}:{b}:{c}::/48"))
}

/// The client address of a portal request.  `peer` is the TCP peer.  When
/// the peer is one of `trusted_proxies` (`CERTSVC_TRUSTED_PROXIES`, the
/// documented TLS-terminating reverse proxy; ONE trusted hop is supported),
/// the client is the RIGHTMOST `X-Forwarded-For` entry: the one that proxy
/// appended itself.  Entries to its left were sent by the client and are
/// ignored, so a client cannot choose its own key.  A request from any
/// other peer is keyed by the peer; its `X-Forwarded-For` is ignored.
///
/// `forwarded_for` is `None` when a header line was not valid ASCII: the
/// whole header is then untrusted (final-fix2 review N-5).  Then, and when
/// the rightmost entry is missing or not a bare IP address (`ip:port`,
/// `unknown`), the source falls back to the proxy address, logged
/// (`event=login_source_fallback`): every such request shares ONE source
/// budget.  Addresses compare canonically (`::ffff:a.b.c.d` = `a.b.c.d`).
pub fn client_source(
    peer: IpAddr,
    forwarded_for: Option<&[&str]>,
    trusted_proxies: &[IpAddr],
) -> IpAddr {
    let peer = peer.to_canonical();
    if !trusted_proxies
        .iter()
        .any(|proxy| proxy.to_canonical() == peer)
    {
        return peer;
    }
    let client = forwarded_for
        .and_then(|lines| lines.last())
        .and_then(|header| header.rsplit(',').next())
        .and_then(|entry| entry.trim().parse::<IpAddr>().ok())
        .map(|client| client.to_canonical());
    client.unwrap_or_else(|| {
        log_source_fallback(peer, forwarded_for.is_none());
        peer
    })
}

/// `event=login_source_fallback`, at most once per minute with the number
/// of fallbacks since the last line (final-fix3 review m-5): a client
/// cannot flood the log with crafted headers.
fn log_source_fallback(peer: IpAddr, not_ascii: bool) {
    use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(i64::MIN);
    static SUPPRESSED: AtomicU64 = AtomicU64::new(0);
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let last = LAST.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= 60
        && LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        let suppressed = SUPPRESSED.swap(0, Ordering::Relaxed);
        eprintln!(
            "event=login_source_fallback peer={peer} reason={} suppressed_since_last={suppressed}",
            if not_ascii {
                "x_forwarded_for_not_ascii"
            } else {
                "x_forwarded_for_missing_or_unparsable"
            }
        );
    } else {
        SUPPRESSED.fetch_add(1, Ordering::Relaxed);
    }
}

/// The slots one admitted attempt holds.
#[derive(Debug, Clone)]
struct Slots {
    source_key: Option<String>,
    source: Option<Slot>,
    prefix: Option<Slot>,
}

impl LoginRateLimiter {
    /// A limiter whose durable per-address counter is keyed with `key`
    /// (`CERTSVC_LOGIN_THROTTLE_KEY`).  Every instance of a deployment must
    /// use the same key.
    pub fn with_account_key(key: [u8; 32]) -> Self {
        Self {
            attempts: Mutex::new(Attempts::default()),
            account_key: key,
        }
    }

    const fn account_key(&self) -> &[u8; 32] {
        &self.account_key
    }

    fn lock(&self) -> MutexGuard<'_, Attempts> {
        self.attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn check(
        &self,
        source: Option<&str>,
        now: OffsetDateTime,
    ) -> Result<LoginReservation<'_>, LoginError> {
        let now = now.unix_timestamp();
        let mut guard = self.lock();
        let attempts = &mut *guard;
        attempts.sources.prune(now);
        attempts.prefixes.prune(now);
        if attempts.in_flight >= MAX_GLOBAL_IN_FLIGHT {
            return Err(LoginError::RateLimited);
        }
        let key = attempts.hash_key;
        let prefix = source.and_then(prefix_key);
        if let (Some(source), Some(prefix)) = (source, &prefix) {
            let hot = attempts.prefixes.window(&key, prefix).failures >= PREFIX_FAILURE_LIMIT;
            let known_good = attempts
                .known_good
                .get(source)
                .is_some_and(|at| now.saturating_sub(*at) < KNOWN_GOOD_SECONDS);
            if hot && !known_good {
                return Err(LoginError::RateLimited);
            }
        }
        // Both plans are decided before anything changes.  A NEW IPv6 source
        // gets an entry only while its /48 holds fewer than
        // `ENTRIES_PER_PREFIX`; otherwise it shares fallback buckets.
        let allow_entry = match (source, &prefix) {
            (Some(source), Some(prefix)) if !attempts.sources.entries.contains_key(source) => {
                attempts
                    .sources
                    .entries
                    .keys()
                    .filter(|key| prefix_key(key).as_deref() == Some(prefix.as_str()))
                    .count()
                    < ENTRIES_PER_PREFIX
            }
            _ => true,
        };
        let source_plan = source
            .map(|source| {
                attempts
                    .sources
                    .plan(&key, source, SOURCE_FAILURE_LIMIT, allow_entry)
            })
            .transpose()?;
        let prefix_plan = prefix
            .as_deref()
            .map(|prefix| attempts.prefixes.plan(&key, prefix, u32::MAX, true))
            .transpose()?;
        let slots = Slots {
            source_key: source.map(str::to_owned),
            source: source_plan.map(|plan| attempts.sources.reserve(plan, now)),
            prefix: prefix_plan.map(|plan| attempts.prefixes.reserve(plan, now)),
        };
        attempts.in_flight += 1;
        Ok(LoginReservation::new(self, slots))
    }

    fn settle(&self, slots: &Slots, failed: bool, success_at: Option<i64>) {
        let mut guard = self.lock();
        let attempts = &mut *guard;
        attempts.in_flight = attempts.in_flight.saturating_sub(1);
        if let Some(slot) = &slots.source {
            attempts.sources.settle(slot, failed);
        }
        if let Some(slot) = &slots.prefix {
            attempts.prefixes.settle(slot, failed);
        }
        // Known-good is consulted only for IPv6 (hot /48), so only IPv6
        // sources are recorded (m-2).  One /48 holds at most
        // ENTRIES_PER_PREFIX of them: a farmed prefix evicts its own oldest.
        if let (Some(at), Some(source)) = (success_at, &slots.source_key) {
            if let Some(prefix) = prefix_key(source) {
                if !attempts.known_good.contains_key(source) {
                    let same_prefix = attempts
                        .known_good
                        .keys()
                        .filter(|key| prefix_key(key).as_deref() == Some(prefix.as_str()))
                        .count();
                    let evict = if same_prefix >= ENTRIES_PER_PREFIX {
                        attempts
                            .known_good
                            .iter()
                            .filter(|(key, _)| prefix_key(key).as_deref() == Some(prefix.as_str()))
                            .min_by_key(|(_, at)| **at)
                            .map(|(key, _)| key.clone())
                    } else if attempts.known_good.len() >= KNOWN_GOOD_SOURCES {
                        attempts
                            .known_good
                            .iter()
                            .min_by_key(|(_, at)| **at)
                            .map(|(key, _)| key.clone())
                    } else {
                        None
                    };
                    if let Some(oldest) = evict {
                        attempts.known_good.remove(&oldest);
                    }
                }
                attempts.known_good.insert(source.clone(), at);
            }
        }
    }
}

/// An attempt other than a sign-in that guesses a secret (gate I6 part 3:
/// an invite token on `/portal/invite`, the current password or code on
/// `/portal/account`), counted by the SAME per-source limiter as sign-in:
/// one budget per client source for every guess, so a source that burnt
/// its sign-in budget cannot keep guessing invite tokens and the other way
/// round.  There is no per-account counter here (an invite token is not an
/// account; self-service runs inside a session).  Dropping it unsettled
/// counts no failure.
pub struct SourceAttempt<'a>(LoginReservation<'a>);

impl SourceAttempt<'_> {
    /// The guess was wrong: one failure for the source.
    pub fn fail(self) {
        self.0.fail(OffsetDateTime::now_utc());
    }

    /// Not a wrong guess (success, or a refusal that reveals nothing).
    pub fn done(self) {
        self.0.cancel();
    }
}

impl LoginRateLimiter {
    /// Admits one [`SourceAttempt`] from `source` (`source_key`; `None`
    /// when the router runs without connection info: the global in-flight
    /// cap only, as for sign-in), or `RateLimited`.
    pub fn begin_source_attempt(
        &self,
        source: Option<&str>,
        now: OffsetDateTime,
    ) -> Result<SourceAttempt<'_>, LoginError> {
        self.check(source, now).map(SourceAttempt)
    }
}

/// One admitted attempt and the counters it holds an in-flight slot in.
struct LoginReservation<'a> {
    limiter: &'a LoginRateLimiter,
    slots: Slots,
    settled: bool,
}

impl<'a> LoginReservation<'a> {
    const fn new(limiter: &'a LoginRateLimiter, slots: Slots) -> Self {
        Self {
            limiter,
            slots,
            settled: false,
        }
    }

    fn fail(mut self, _now: OffsetDateTime) {
        self.limiter.settle(&self.slots, true, None);
        self.settled = true;
    }

    fn succeed(mut self, now: OffsetDateTime) {
        self.limiter
            .settle(&self.slots, false, Some(now.unix_timestamp()));
        self.settled = true;
    }

    fn cancel(mut self) {
        self.limiter.settle(&self.slots, false, None);
        self.settled = true;
    }
}

impl Drop for LoginReservation<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.limiter.settle(&self.slots, false, None);
        }
    }
}

/// The development/test key of the per-address counter
/// (`CERTSVC_LOGIN_THROTTLE_KEY` is required under `prod`, main.rs).  Not a
/// secret: it only has to be stable across restarts and instances.
pub const DEV_ACCOUNT_KEY: [u8; 32] = *b"certsvc-dev-login-throttle-key!!";

/// HMAC-SHA-256 (RFC 2104) of `message` under `key`, built on `sha2` (no
/// new dependency).
fn hmac_sha256(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    let mut inner = [0x36_u8; 64];
    let mut outer = [0x5c_u8; 64];
    for (index, byte) in key.iter().enumerate() {
        inner[index] ^= byte;
        outer[index] ^= byte;
    }
    let inner_hash = Sha256::new()
        .chain_update(inner)
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(outer)
        .chain_update(inner_hash)
        .finalize()
        .into()
}

/// The `login_throttle` key of a NORMALISED address (trimmed, lowercase):
/// HMAC-SHA-256 under the server key, so the table never holds an address.
pub fn account_key(key: &[u8; 32], normalised_email: &str) -> [u8; 32] {
    hmac_sha256(key, normalised_email.as_bytes())
}

/// Counts one sign-in attempt for an ADDRESS, known or unknown (migration
/// 0014; final-fix3 review F-2): ONE upsert in its own short transaction,
/// before argon2, the same for every attempt, so database work does not
/// reveal whether the address has an account.  Returns `false` when the
/// address already used `LOGIN_FAILURE_LIMIT` attempts in the current
/// window (locked): the caller then verifies against the dummy hash and
/// answers exactly like a wrong password.  The window runs on the database
/// clock (m-1).  The statement that reaches the limit logs
/// `event=login_account_locked` (m-8); no tenant audit row is written on
/// this path (it would differ for known and unknown addresses).  Touches
/// only its own row (never the tenant policy row), with short lock and
/// statement timeouts.
async fn claim_attempt(
    pool: &PgPool,
    email_key: &[u8; 32],
    source: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    sqlx::query(
        "SELECT set_config('lock_timeout', '2s', true), \
                set_config('statement_timeout', '2s', true)",
    )
    .execute(&mut *transaction)
    .await?;
    let window = Duration::seconds(LOGIN_WINDOW_SECONDS);
    let expired = "(t.window_started_at <= statement_timestamp() - $2)";
    // Every SET expression sees the OLD row; the conflict WHERE is
    // re-checked on the newest version under concurrency, so exactly
    // LOGIN_FAILURE_LIMIT concurrent attempts are admitted per window.
    let claimed = sqlx::query_scalar::<_, i32>(&format!(
        "INSERT INTO login_throttle AS t (email_key, failures, window_started_at) \
         VALUES ($1, 1, statement_timestamp()) \
         ON CONFLICT (email_key) DO UPDATE SET \
             failures = CASE WHEN {expired} THEN 1 ELSE t.failures + 1 END, \
             window_started_at = CASE WHEN {expired} THEN statement_timestamp() \
                                      ELSE t.window_started_at END, \
             lockout_until = CASE \
                 WHEN NOT {expired} AND t.failures + 1 >= $3 \
                     THEN t.window_started_at + $2 \
                 ELSE NULL END \
         WHERE {expired} OR t.failures < $3 \
         RETURNING failures"
    ))
    .bind(&email_key[..])
    .bind(window)
    .bind(LOGIN_FAILURE_LIMIT)
    .fetch_optional(&mut *transaction)
    .await?;
    transaction.commit().await?;
    if claimed == Some(LOGIN_FAILURE_LIMIT) {
        let mut label = String::with_capacity(16);
        for byte in &email_key[..8] {
            label.push_str(&format!("{byte:02x}"));
        }
        eprintln!(
            "event=login_account_locked key={label} source={} at={}",
            source.unwrap_or("-"),
            OffsetDateTime::now_utc()
        );
    }
    Ok(claimed.is_some())
}

/// Deletes up to `limit` `login_throttle` rows whose window ended (no
/// policy-row lock).  The expiry condition is repeated on the outer DELETE
/// (merge-gate M-1), so a row whose window restarted between the
/// sub-select and the delete is kept.  Returns how many.
pub async fn prune_login_throttle(pool: &PgPool, limit: i64) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "DELETE FROM login_throttle WHERE email_key IN ( \
             SELECT email_key FROM login_throttle \
             WHERE window_started_at <= statement_timestamp() - $1 LIMIT $2) \
           AND window_started_at <= statement_timestamp() - $1",
    )
    .bind(Duration::seconds(LOGIN_WINDOW_SECONDS))
    .bind(limit)
    .execute(pool)
    .await
    .map(|result| result.rows_affected())
}

/// Rows deleted per prune statement, and statements per sweep.
const PRUNE_BATCH: i64 = 10_000;
const PRUNE_BATCHES_PER_SWEEP: usize = 50;
/// How often main.rs sweeps (merge-gate M-3): independent of the bundle
/// scheduler, so a deployment without it still prunes.
pub const PRUNE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

/// One sweep (merge-gate M-3): batches of `PRUNE_BATCH` until a batch
/// deletes fewer, at most `PRUNE_BATCHES_PER_SWEEP` (500k rows per minute,
/// far above what the source limiter and argon2 let a spray insert).
pub async fn prune_login_throttle_sweep(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let mut total = 0;
    for _ in 0..PRUNE_BATCHES_PER_SWEEP {
        let deleted = prune_login_throttle(pool, PRUNE_BATCH).await?;
        total += deleted;
        if deleted < PRUNE_BATCH as u64 {
            break;
        }
    }
    Ok(total)
}

fn hash_permits() -> Arc<Semaphore> {
    static PERMITS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    PERMITS
        .get_or_init(|| Arc::new(Semaphore::new(MAX_CONCURRENT_HASHES)))
        .clone()
}

/// argon2 verification on the blocking pool behind `MAX_CONCURRENT_HASHES`
/// permits (I5).  The permit moves into the blocking task, so a dropped
/// sign-in future cannot release it while the hash still runs.  `None`
/// verifies against the dummy hash (uniform cost for unknown accounts).
pub(crate) async fn password_matches_blocking(hash: Option<String>, password: &str) -> bool {
    let Ok(permit) = hash_permits().acquire_owned().await else {
        return false;
    };
    let password = password.to_owned();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        match hash {
            Some(hash) => password_matches(&hash, &password),
            None => password_matches(dummy_password_hash(), &password),
        }
    })
    .await
    .unwrap_or(false)
}

/// Shortest and longest password accepted anywhere (bootstrap, invite
/// enrolment, self-service change).  The upper bound matches the sign-in
/// input limit, so every password that can be set can be typed at sign-in.
pub const PASSWORD_MIN_BYTES: usize = 12;
pub const PASSWORD_MAX_BYTES: usize = 1024;

/// The password rule (`PASSWORD_MIN_BYTES..=PASSWORD_MAX_BYTES` bytes),
/// shared by `bootstrap --dev` and `users` (gate I6).
pub fn password_acceptable(password: &str) -> bool {
    (PASSWORD_MIN_BYTES..=PASSWORD_MAX_BYTES).contains(&password.len())
}

/// A base32 TOTP secret the sign-in path can use (SHA-1, 6 digits, 30 s;
/// `totp_rs` refuses secrets shorter than 128 bits).
pub fn valid_totp_secret(secret: &str) -> bool {
    secret.len() <= 128
        && Secret::Encoded(secret.to_owned())
            .to_bytes()
            .ok()
            .and_then(|secret| TOTP::new(Algorithm::SHA1, 6, 1, TOTP_STEP_SECONDS, secret).ok())
            .is_some()
}

/// [`hash_password`] on the blocking pool behind the same permits as
/// verification; `None` when hashing fails.
pub(crate) async fn hash_password_blocking(password: &str) -> Option<String> {
    let permit = hash_permits().acquire_owned().await.ok()?;
    let password = password.to_owned();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        hash_password(&password).ok()
    })
    .await
    .ok()
    .flatten()
}

pub fn hash_password(password: &str) -> Result<String, argon2::password_hash::Error> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
}

fn password_matches(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).ok().is_some_and(|parsed| {
        Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok()
    })
}

fn dummy_password_hash() -> &'static str {
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| {
        hash_password("not-a-real-account-password")
            .expect("the fixed dummy password can be hashed")
    })
}

const TOTP_STEP_SECONDS: u64 = 30;

fn digits_equal(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left
            .bytes()
            .zip(right.bytes())
            .fold(0_u8, |diff, (a, b)| diff | (a ^ b))
            == 0
}

/// The TOTP time step (`timestamp / 30`) whose code equals `code`, searching
/// the current step and one step of skew either side; the greatest match wins.
///
/// Replay protection (2026-11-26) needs the step the code belongs to, not just
/// "valid now": a +1-skew code accepted at step `s` claims `s + 1`, so the
/// genuine step-`s` code seen afterwards is refused.  This replaces
/// `totp_rs::TOTP::check`, which only answers yes/no and computes
/// `time / step - skew` in u64 — it underflows (a debug-build panic) for
/// timestamps below 30 s, which is why the old code special-cased
/// `timestamp < 30` by generating steps 0 and 1 by hand.  `checked_sub` keeps
/// that behaviour: at step 0 only steps 0 and 1 are candidates.  Every
/// candidate is generated and compared without early exit.
pub fn matched_totp_step(secret: &str, code: &str, timestamp: u64) -> Option<u64> {
    if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let totp = Secret::Encoded(secret.to_owned())
        .to_bytes()
        .ok()
        .and_then(|secret| TOTP::new(Algorithm::SHA1, 6, 1, TOTP_STEP_SECONDS, secret).ok())?;
    let current = timestamp / TOTP_STEP_SECONDS;
    let mut matched = None;
    for step in [
        current.checked_sub(1),
        Some(current),
        current.checked_add(1),
    ]
    .into_iter()
    .flatten()
    {
        let Some(at) = step.checked_mul(TOTP_STEP_SECONDS) else {
            continue;
        };
        if digits_equal(&totp.generate(at), code) {
            matched = Some(step);
        }
    }
    matched
}

/// Stateless check only (is the code valid for some step in the window).
/// Sign-in must go through [`login`], which also refuses replayed steps.
pub fn verify_totp(secret: &str, code: &str, timestamp: u64) -> bool {
    matched_totp_step(secret, code, timestamp).is_some()
}

#[derive(sqlx::FromRow)]
struct AccountRow {
    id: Uuid,
    tenant_id: Option<Uuid>,
    email: String,
    role: String,
    password_hash: Option<String>,
    totp_secret: Option<String>,
    state: String,
}

/// Sign-in without a known client source (the durable account limit and the
/// global in-flight cap only); the portal uses [`login_from`].
pub async fn login(
    pool: &PgPool,
    limiter: &LoginRateLimiter,
    email: &str,
    password: &str,
    code: &str,
    now: OffsetDateTime,
) -> Result<IssuedSession, LoginError> {
    login_from(pool, limiter, None, email, password, code, now).await
}

/// Sign-in from client `source` (`source_key` of `client_source`).
pub async fn login_from(
    pool: &PgPool,
    limiter: &LoginRateLimiter,
    source: Option<&str>,
    email: &str,
    password: &str,
    code: &str,
    now: OffsetDateTime,
) -> Result<IssuedSession, LoginError> {
    let email = email.trim().to_lowercase();
    if email.len() > 254 || password.len() > 1024 || code.len() > 16 {
        return Err(LoginError::Invalid);
    }
    let reservation = limiter.check(source, now)?;
    let account = sqlx::query_as::<_, AccountRow>(
        "SELECT id, tenant_id, email, role, password_hash, totp_secret, state \
         FROM users WHERE email = $1",
    )
    .bind(&email)
    .fetch_optional(pool)
    .await;
    let account = match account {
        Ok(account) => account,
        Err(error) => {
            reservation.cancel();
            return Err(LoginError::Database(error));
        }
    };
    // The durable per-address limit (migration 0014), counted BEFORE argon2
    // for EVERY attempt, known address or not (F-2).  A locked address is
    // verified against the dummy hash and answered like a wrong password, so
    // known, unknown and locked addresses look the same.
    let email_key = account_key(limiter.account_key(), &email);
    let admitted = match claim_attempt(pool, &email_key, source).await {
        Ok(admitted) => admitted,
        Err(error) => {
            reservation.cancel();
            return Err(LoginError::Database(error));
        }
    };
    // Only an ACTIVE account is a candidate (gate I6).  An invited,
    // disabled or removed account is treated exactly like an unknown
    // address: verified against the dummy hash, refused with the same
    // error after the same work, so the answer reveals no account state.
    let account = account.filter(|account| admitted && account.state == "active");
    let password_ok = password_matches_blocking(
        account
            .as_ref()
            .and_then(|account| account.password_hash.clone()),
        password,
    )
    .await;
    let timestamp = u64::try_from(now.unix_timestamp()).unwrap_or(0);
    let authenticated = account.and_then(|account| {
        if !password_ok {
            return None;
        }
        let step = matched_totp_step(account.totp_secret.as_deref()?, code, timestamp)
            .and_then(|step| i64::try_from(step).ok())?;
        let role = Role::from_db(&account.role)?;
        Some((account, role, step))
    });
    let Some((account, role, step)) = authenticated else {
        reservation.fail(now);
        return Err(LoginError::Invalid);
    };
    // A replayed (or older) step is refused exactly like a wrong code: same
    // limiter failure, same LoginError::Invalid, same response.
    match issue_session(
        pool,
        &email_key,
        account.id,
        account.tenant_id,
        account.email,
        role,
        step,
        now,
    )
    .await
    {
        Ok(Some(session)) => {
            reservation.succeed(now);
            Ok(session)
        }
        Ok(None) => {
            reservation.fail(now);
            Err(LoginError::Invalid)
        }
        Err(error) => {
            reservation.cancel();
            Err(LoginError::Database(error))
        }
    }
}

/// Claim TOTP step `step` for the user: succeeds only when it is strictly
/// greater than the last accepted step.  One conditional UPDATE inside the
/// session transaction, so concurrent sign-ins with the same code serialise
/// on the row lock and exactly one sees its WHERE clause still true.
async fn claim_totp_step(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    user_id: Uuid,
    tenant_id: Option<Uuid>,
    step: i64,
) -> Result<bool, sqlx::Error> {
    let claimed: Option<Uuid> = sqlx::query_scalar(
        "UPDATE users SET totp_last_step = $3 \
         WHERE id = $1 AND tenant_id IS NOT DISTINCT FROM $2::uuid AND state = 'active' \
           AND (totp_last_step IS NULL OR totp_last_step < $3) \
         RETURNING id",
    )
    .bind(user_id)
    .bind(tenant_id)
    .bind(step)
    .fetch_optional(&mut **transaction)
    .await?;
    Ok(claimed.is_some())
}

#[derive(sqlx::FromRow)]
struct SessionRow {
    id: Uuid,
    tenant_id: Option<Uuid>,
    email: String,
    role: String,
    csrf_hash: Vec<u8>,
    idle_expires_at: OffsetDateTime,
    absolute_expires_at: OffsetDateTime,
}

fn random_token() -> String {
    let mut bytes = [0_u8; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) fn hash_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

#[allow(clippy::too_many_arguments)]
async fn issue_session(
    pool: &PgPool,
    email_key: &[u8; 32],
    user_id: Uuid,
    tenant_id: Option<Uuid>,
    email: String,
    role: Role,
    totp_step: i64,
    now: OffsetDateTime,
) -> Result<Option<IssuedSession>, sqlx::Error> {
    let mut transaction = pool.begin().await?;
    if !claim_totp_step(&mut transaction, user_id, tenant_id, totp_step).await? {
        transaction.rollback().await?;
        return Ok(None);
    }
    // A fully successful sign-in (password AND a fresh TOTP step) clears the
    // address's durable counter (migration 0014).
    sqlx::query("DELETE FROM login_throttle WHERE email_key = $1")
        .bind(&email_key[..])
        .execute(&mut *transaction)
        .await?;
    let token = random_token();
    let csrf_token = random_token();
    let token_hash = hash_token(&token);
    let csrf_hash = hash_token(&csrf_token);
    let idle_expires_at = now + Duration::seconds(SESSION_IDLE_SECONDS);
    let absolute_expires_at = now + Duration::seconds(SESSION_ABSOLUTE_SECONDS);
    sqlx::query(
        "DELETE FROM sessions WHERE user_id = $1 AND tenant_id IS NOT DISTINCT FROM $2::uuid",
    )
    .bind(user_id)
    .bind(tenant_id)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "INSERT INTO sessions \
         (token_hash, user_id, tenant_id, csrf_hash, created_at, last_seen_at, \
          idle_expires_at, absolute_expires_at) \
         VALUES ($1, $2, $3, $4, $5, $5, $6, $7)",
    )
    .bind(&token_hash)
    .bind(user_id)
    .bind(tenant_id)
    .bind(&csrf_hash)
    .bind(now)
    .bind(idle_expires_at)
    .bind(absolute_expires_at)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await?;
    Ok(Some(IssuedSession {
        token,
        csrf_token,
        user: AuthenticatedUser {
            id: user_id,
            tenant_id,
            email,
            role,
            token_hash,
            csrf_hash,
        },
    }))
}

pub async fn authenticate(
    pool: &PgPool,
    token: &str,
    now: OffsetDateTime,
) -> Result<Option<AuthenticatedUser>, sqlx::Error> {
    let token_hash = hash_token(token);
    let session = sqlx::query_as::<_, SessionRow>(
        "SELECT u.id, u.tenant_id, u.email, u.role, s.csrf_hash, \
                s.idle_expires_at, s.absolute_expires_at \
         FROM sessions s JOIN users u ON u.id = s.user_id \
         WHERE s.token_hash = $1 AND u.state = 'active'",
    )
    .bind(&token_hash)
    .fetch_optional(pool)
    .await?;
    let Some(session) = session else {
        return Ok(None);
    };
    let Some(role) = Role::from_db(&session.role) else {
        return Ok(None);
    };
    if now >= session.idle_expires_at || now >= session.absolute_expires_at {
        revoke_session(pool, &token_hash, session.id, session.tenant_id).await?;
        return Ok(None);
    }
    let idle_expires_at = std::cmp::min(
        now + Duration::seconds(SESSION_IDLE_SECONDS),
        session.absolute_expires_at,
    );
    let updated = sqlx::query(
        "UPDATE sessions SET last_seen_at = $4, idle_expires_at = $5 \
         WHERE token_hash = $1 AND user_id = $2 \
           AND tenant_id IS NOT DISTINCT FROM $3::uuid \
           AND idle_expires_at > $4 AND absolute_expires_at > $4",
    )
    .bind(&token_hash)
    .bind(session.id)
    .bind(session.tenant_id)
    .bind(now)
    .bind(idle_expires_at)
    .execute(pool)
    .await?;
    if updated.rows_affected() != 1 {
        return Ok(None);
    }
    Ok(Some(AuthenticatedUser {
        id: session.id,
        tenant_id: session.tenant_id,
        email: session.email,
        role,
        token_hash,
        csrf_hash: session.csrf_hash,
    }))
}

pub async fn verify_csrf(
    pool: &PgPool,
    user: &AuthenticatedUser,
    form_token: &str,
    cookie_token: Option<&str>,
    now: OffsetDateTime,
) -> Result<bool, sqlx::Error> {
    let Some(cookie_token) = cookie_token else {
        return Ok(false);
    };
    if form_token.len() != 43 || cookie_token.len() != 43 || form_token != cookie_token {
        return Ok(false);
    }
    let presented_hash = hash_token(form_token);
    if presented_hash != user.csrf_hash {
        return Ok(false);
    }
    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS (\
             SELECT 1 FROM sessions \
             WHERE token_hash = $1 AND user_id = $2 \
               AND tenant_id IS NOT DISTINCT FROM $3::uuid AND csrf_hash = $4 \
               AND idle_expires_at > $5 AND absolute_expires_at > $5\
         )",
    )
    .bind(&user.token_hash)
    .bind(user.id)
    .bind(user.tenant_id)
    .bind(presented_hash)
    .bind(now)
    .fetch_one(pool)
    .await?;
    Ok(valid)
}

async fn revoke_session(
    pool: &PgPool,
    token_hash: &[u8],
    user_id: Uuid,
    tenant_id: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM sessions WHERE token_hash = $1 AND user_id = $2 \
           AND tenant_id IS NOT DISTINCT FROM $3::uuid",
    )
    .bind(token_hash)
    .bind(user_id)
    .bind(tenant_id)
    .execute(pool)
    .await
    .map(|_| ())
}

pub async fn logout(pool: &PgPool, user: &AuthenticatedUser) -> Result<(), sqlx::Error> {
    revoke_session(pool, &user.token_hash, user.id, user.tenant_id).await
}

#[derive(Debug)]
pub enum BootstrapError {
    Invalid(&'static str),
    Database,
}

impl fmt::Display for BootstrapError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
            Self::Database => formatter.write_str("bootstrap database operation failed"),
        }
    }
}

impl std::error::Error for BootstrapError {}

pub async fn bootstrap_dev(pool: &PgPool, environment: Environment) -> Result<(), BootstrapError> {
    if environment != Environment::Dev {
        return Err(BootstrapError::Invalid(
            "bootstrap --dev is forbidden outside CERTSVC_ENV=dev",
        ));
    }
    let email = env::var("CERTSVC_BOOTSTRAP_EMAIL")
        .ok()
        .map(|value| value.trim().to_lowercase())
        .filter(|value| value.len() <= 254 && value.contains('@'))
        .ok_or(BootstrapError::Invalid(
            "CERTSVC_BOOTSTRAP_EMAIL is required",
        ))?;
    let password = env::var("CERTSVC_BOOTSTRAP_PASSWORD")
        .ok()
        .filter(|value| password_acceptable(value))
        .ok_or(BootstrapError::Invalid(
            "CERTSVC_BOOTSTRAP_PASSWORD must contain 12 to 1024 bytes",
        ))?;
    let totp_secret = env::var("CERTSVC_BOOTSTRAP_TOTP_SECRET")
        .ok()
        .filter(|value| valid_totp_secret(value))
        .ok_or(BootstrapError::Invalid(
            "CERTSVC_BOOTSTRAP_TOTP_SECRET must be a valid base32 TOTP secret",
        ))?;
    let role = match env::var("CERTSVC_BOOTSTRAP_ROLE").as_deref() {
        Ok("operator") => Role::Operator,
        Ok("hospital_admin") => Role::HospitalAdmin,
        Ok("hospital_approver") => Role::HospitalApprover,
        _ => {
            return Err(BootstrapError::Invalid(
                "CERTSVC_BOOTSTRAP_ROLE must be operator, hospital_admin, or hospital_approver",
            ))
        }
    };
    let tenant_value = env::var("CERTSVC_BOOTSTRAP_TENANT_ID").ok();
    let tenant_id = match (role, tenant_value) {
        (Role::Operator, None) => None,
        (Role::Operator, Some(_)) => {
            return Err(BootstrapError::Invalid(
                "operator bootstrap must not set CERTSVC_BOOTSTRAP_TENANT_ID",
            ))
        }
        (_, Some(value)) => Some(
            Uuid::parse_str(&value)
                .map_err(|_| BootstrapError::Invalid("invalid bootstrap tenant identifier"))?,
        ),
        (_, None) => {
            return Err(BootstrapError::Invalid(
                "hospital bootstrap requires CERTSVC_BOOTSTRAP_TENANT_ID",
            ))
        }
    };
    let password_hash =
        hash_password(&password).map_err(|_| BootstrapError::Invalid("password hashing failed"))?;
    sqlx::query(
        "INSERT INTO users (tenant_id, email, role, password_hash, totp_secret, state) \
         VALUES ($1, $2, $3, $4, $5, 'active')",
    )
    .bind(tenant_id)
    .bind(email)
    .bind(role.as_str())
    .bind(password_hash)
    .bind(totp_secret)
    .execute(pool)
    .await
    .map_err(|_| BootstrapError::Database)?;
    Ok(())
}

#[cfg(test)]
mod rate_limit_tests {
    use std::{net::IpAddr, sync::Arc};

    use tokio::{sync::Barrier, task::JoinSet};

    use super::{
        client_source, prefix_key, source_key, AttemptWindow, LoginError, LoginRateLimiter, Table,
        MAX_TRACKED_LOGIN_KEYS, PREFIX_FAILURE_LIMIT, PREFIX_IN_FLIGHT_LIMIT, SOURCE_FAILURE_LIMIT,
        SOURCE_IN_FLIGHT_LIMIT,
    };
    use time::OffsetDateTime;

    async fn concurrent_attempts(limiter: Arc<LoginRateLimiter>, count: usize) -> (usize, usize) {
        let now = OffsetDateTime::now_utc();
        let start = Arc::new(Barrier::new(count + 1));
        let settle = Arc::new(Barrier::new(count));
        let mut tasks = JoinSet::new();
        for _ in 0..count {
            let limiter = limiter.clone();
            let start = start.clone();
            let settle = settle.clone();
            tasks.spawn(async move {
                start.wait().await;
                let result = limiter.check(None, now);
                settle.wait().await;
                match result {
                    Ok(reservation) => {
                        reservation.fail(now);
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            });
        }
        start.wait().await;
        let mut evaluated = 0;
        let mut throttled = 0;
        while let Some(result) = tasks.join_next().await {
            match result.unwrap() {
                Ok(()) => evaluated += 1,
                Err(LoginError::RateLimited) => throttled += 1,
                Err(_) => panic!("unexpected limiter result"),
            }
        }
        (evaluated, throttled)
    }

    fn fail(limiter: &LoginRateLimiter, source: &str) -> bool {
        let now = OffsetDateTime::now_utc();
        match limiter.check(Some(source), now) {
            Ok(reservation) => {
                reservation.fail(now);
                true
            }
            Err(LoginError::RateLimited) => false,
            Err(_) => panic!("unexpected limiter result"),
        }
    }

    fn window(failures: u32) -> AttemptWindow {
        AttemptWindow {
            started_at: OffsetDateTime::now_utc().unix_timestamp(),
            failures,
            in_flight: 0,
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_global_in_flight_is_bounded() {
        let outcome = concurrent_attempts(Arc::new(LoginRateLimiter::default()), 56).await;
        assert_eq!(outcome, (32, 24), "global in-flight reservation burst");
    }

    /// One source is bounded, a success does not reset its failures, and
    /// other sources are unaffected.
    #[test]
    fn one_source_is_bounded_and_cannot_launder_failures() {
        let limiter = LoginRateLimiter::default();
        let now = OffsetDateTime::now_utc();
        let attacker = "192.0.2.1";
        for _ in 0..(SOURCE_FAILURE_LIMIT - 1) {
            assert!(fail(&limiter, attacker));
        }
        limiter.check(Some(attacker), now).unwrap().succeed(now);
        assert!(fail(&limiter, attacker));
        assert!(!fail(&limiter, attacker), "source limit");
        limiter
            .check(Some("192.0.2.2"), now)
            .expect("another source is not limited")
            .succeed(now);
    }

    #[test]
    fn source_and_prefix_in_flight_are_bounded() {
        let limiter = LoginRateLimiter::default();
        let now = OffsetDateTime::now_utc();
        let held = (0..SOURCE_IN_FLIGHT_LIMIT)
            .map(|_| limiter.check(Some("192.0.2.5"), now).unwrap())
            .collect::<Vec<_>>();
        assert!(matches!(
            limiter.check(Some("192.0.2.5"), now),
            Err(LoginError::RateLimited)
        ));
        drop(held);
        // One /48 cannot hold more than PREFIX_IN_FLIGHT_LIMIT slots, well
        // below the global cap, whatever its /64s.
        let held = (0..PREFIX_IN_FLIGHT_LIMIT)
            .map(|index| {
                limiter
                    .check(Some(&format!("2001:db8:9:{index:x}::/64")), now)
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert!(matches!(
            limiter.check(Some("2001:db8:9:ffff::/64"), now),
            Err(LoginError::RateLimited)
        ));
        drop(held);
    }

    /// Final-fix2 review N-2: a hot /48 is CAPPED.  Rotating thousands of
    /// /64s of one /48 yields at most PREFIX_FAILURE_LIMIT wrong attempts per
    /// window; a source that signed in successfully before still gets in.
    #[test]
    fn hot_slash48_is_capped_except_known_good_sources() {
        let limiter = LoginRateLimiter::default();
        let now = OffsetDateTime::now_utc();
        let host = |subnet: u32| format!("2001:db8:7:{subnet:x}::/64");
        // A nurse's /64 signs in successfully first.
        limiter
            .check(Some(&host(0xfffe)), now)
            .unwrap()
            .succeed(now);
        let admitted = (1..2000)
            .filter(|subnet| fail(&limiter, &host(*subnet)))
            .count();
        assert_eq!(
            admitted, PREFIX_FAILURE_LIMIT as usize,
            "one /48 gets PREFIX_FAILURE_LIMIT wrong attempts per window, no more"
        );
        assert!(
            !fail(&limiter, &host(5000)),
            "a fresh /64 of the hot /48 is refused"
        );
        limiter
            .check(Some(&host(0xfffe)), now)
            .expect("a known-good /64 inside a hot /48 still signs in")
            .succeed(now);
        // Another /48 is unaffected.
        limiter
            .check(Some("2001:db8:8:1::/64"), now)
            .expect("another /48")
            .succeed(now);
    }

    /// Security review of 53c317e9, finding 3, with eviction removed
    /// (final-fix2 review N-1): a full source table counts new keys in
    /// fallback buckets, a bucket at the limit refuses, a key that later
    /// gets an entry starts from its bucket's count, and nothing is ever
    /// evicted.
    #[test]
    fn full_source_table_uses_buckets_and_never_evicts() {
        let key = [7_u8; 32];
        let now = OffsetDateTime::now_utc().unix_timestamp();
        let mut table = Table::new(SOURCE_IN_FLIGHT_LIMIT, b's');
        for index in 0..MAX_TRACKED_LOGIN_KEYS {
            table.entries.insert(format!("one-{index}"), window(1));
        }
        for _ in 0..SOURCE_FAILURE_LIMIT {
            let plan = table
                .plan(&key, "victim", SOURCE_FAILURE_LIMIT, true)
                .unwrap();
            assert!(matches!(plan.slot, super::Slot::Bucket(_)));
            let slot = table.reserve(plan, now);
            table.settle(&slot, true);
        }
        assert_eq!(
            table.entries.len(),
            MAX_TRACKED_LOGIN_KEYS,
            "nothing was evicted"
        );
        assert!(table.entries.contains_key("one-0"));
        table.entries.remove("one-0");
        assert!(matches!(
            table.plan(&key, "victim", SOURCE_FAILURE_LIMIT, true),
            Err(LoginError::RateLimited)
        ));
        let mut partial = Table::new(SOURCE_IN_FLIGHT_LIMIT, b's');
        let index = partial.bucket(&key, "partial");
        partial.buckets[index] = window(7);
        let plan = partial
            .plan(&key, "partial", SOURCE_FAILURE_LIMIT, true)
            .unwrap();
        partial.reserve(plan, now);
        assert_eq!(partial.entries["partial"].failures, 7);
    }

    /// Final-fix3 review (automated finding, m-2): one /48 holds at most
    /// ENTRIES_PER_PREFIX source entries and known-good entries, and only
    /// IPv6 sources are recorded as known-good.
    #[test]
    fn one_prefix_cannot_fill_the_source_or_known_good_tables() {
        let limiter = LoginRateLimiter::default();
        let now = OffsetDateTime::now_utc();
        let host = |subnet: u32| format!("2001:db8:6:{subnet:x}::/64");
        for subnet in 0..200 {
            assert!(fail(&limiter, &host(subnet)));
        }
        for subnet in 1000..1200 {
            limiter
                .check(Some(&host(subnet)), now)
                .unwrap()
                .succeed(now);
        }
        limiter.check(Some("192.0.2.40"), now).unwrap().succeed(now);
        let attempts = limiter.lock();
        let in_prefix = |key: &&String| key.starts_with("2001:db8:6:");
        assert!(
            attempts.sources.entries.keys().filter(in_prefix).count() <= super::ENTRIES_PER_PREFIX
        );
        assert_eq!(
            attempts.known_good.keys().filter(in_prefix).count(),
            super::ENTRIES_PER_PREFIX
        );
        assert!(!attempts.known_good.contains_key("192.0.2.40"));
    }

    /// Merge-gate M-4: known answers for `hmac_sha256`, computed
    /// independently.  The first vector was produced with Python 3:
    /// `hmac.new(bytes(range(32)), b"certsvc login throttle known answer",
    /// hashlib.sha256).hexdigest()`.  The second is RFC 4231 test case 1
    /// (key = 20 bytes 0x0b, zero-padded to 32 here, which HMAC pads with
    /// zeros anyway; data "Hi There").
    #[test]
    fn hmac_sha256_known_answers() {
        let hex = |bytes: [u8; 32]| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let mut key = [0_u8; 32];
        for (index, byte) in key.iter_mut().enumerate() {
            *byte = u8::try_from(index).unwrap();
        }
        assert_eq!(
            hex(super::hmac_sha256(
                &key,
                b"certsvc login throttle known answer"
            )),
            "aa3f8876f049d3d0be69712e2fcf1b3e5d495d34193ce640405f8118150e35ff"
        );
        let mut rfc = [0_u8; 32];
        rfc[..20].fill(0x0b);
        assert_eq!(
            hex(super::hmac_sha256(&rfc, b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        let debug = format!("{:?}", LoginRateLimiter::with_account_key([0x5a; 32]));
        assert!(debug.contains("redacted") && !debug.contains("90"));
    }

    #[test]
    fn client_source_trusts_only_the_configured_proxy() {
        let proxy: IpAddr = "127.0.0.1".parse().unwrap();
        let client: IpAddr = "198.51.100.20".parse().unwrap();
        // Untrusted peer: its X-Forwarded-For is ignored.
        assert_eq!(
            client_source(client, Some(&["203.0.113.1"]), &[proxy]),
            client
        );
        // Trusted proxy: the rightmost entry (appended by the proxy) wins;
        // a spoofed entry the client sent sits to its left.
        assert_eq!(
            client_source(proxy, Some(&["10.0.0.1, 198.51.100.20"]), &[proxy]),
            client
        );
        assert_eq!(
            client_source(proxy, Some(&["10.0.0.1", "198.51.100.20"]), &[proxy]),
            client
        );
        // Missing, garbage or non-ASCII header: the proxy itself.
        assert_eq!(client_source(proxy, Some(&[]), &[proxy]), proxy);
        assert_eq!(client_source(proxy, Some(&["not-an-ip"]), &[proxy]), proxy);
        assert_eq!(client_source(proxy, None, &[proxy]), proxy);
        // No proxy configured: the peer.
        assert_eq!(client_source(proxy, Some(&["198.51.100.20"]), &[]), proxy);
        // An IPv4-mapped peer matches the configured IPv4 proxy.
        let mapped: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
        assert_eq!(
            client_source(mapped, Some(&["198.51.100.20"]), &[proxy]),
            client
        );
        // `ip:port` is not an address: the proxy itself (one shared source).
        assert_eq!(
            client_source(proxy, Some(&["198.51.100.20:4711"]), &[proxy]),
            proxy
        );
        let key = source_key("2001:db8:1:2:3:4:5:6".parse().unwrap());
        assert_eq!(key, "2001:db8:1:2::/64");
        assert_eq!(prefix_key(&key).as_deref(), Some("2001:db8:1::/48"));
        assert_eq!(prefix_key("192.0.2.9"), None);
        assert_eq!(source_key("::ffff:192.0.2.9".parse().unwrap()), "192.0.2.9");
    }
}
