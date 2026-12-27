// src/kernel/firewall.rs — NexusAI OS packet-filter firewall
//
// Provides a stateless, rule-ordered packet filter similar to iptables/nftables
// but designed for a bare-metal no_std environment.
//
// Key design points:
//   • No heap allocations — fixed-capacity arrays only.
//   • Rules are evaluated in order; first match wins.
//   • Actions: Allow, Drop, Reject (sends ICMP unreachable on bare metal this is
//     logged; the network driver decides whether to send real ICMP).
//   • Persistence: binary rule table can be serialised to / loaded from the
//     kernel VFS (same pattern as ssh.rs).
//   • All mutable state lives behind UnsafeCell inside a single static; safe
//     because NexusAI OS is single-core and non-preemptive at the CLI layer.
//   • Hot-reload: rules can be replaced at runtime without rebooting.
//     RULE_GENERATION increments on every live modification so callers can
//     detect staleness without re-reading the full table.

use crate::arch::aarch64;
use crate::kernel::fs;
use crate::kernel::logging::{self, LogOutcome};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

// ── Limits ────────────────────────────────────────────────────────────────────
pub const MAX_RULES: usize = 64;
pub const RULE_COMMENT_LEN: usize = 32;
const POLICY_PATH: &str = "/etc/fw_rules.bin";

// Serialised record size: id(4) + priority(2) + proto(1) + action(1) +
//   src_ip(4) + src_mask(4) + dst_ip(4) + dst_mask(4) +
//   src_port_lo(2) + src_port_hi(2) + dst_port_lo(2) + dst_port_hi(2) +
//   enabled(1) + comment_len(1) + comment(RULE_COMMENT_LEN)
pub const RULE_RECORD_BYTES: usize =
    4 + 2 + 1 + 1 + 4 + 4 + 4 + 4 + 2 + 2 + 2 + 2 + 1 + 1 + RULE_COMMENT_LEN; // = 68
pub const MAX_POLICY_BYTES: usize = MAX_RULES * RULE_RECORD_BYTES + 8; // 8-byte header

// ── Enumerations ──────────────────────────────────────────────────────────────
#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Protocol {
    Any = 0,
    Tcp = 6,
    Udp = 17,
    Icmp = 1,
}

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Action {
    Allow = 0,
    Drop = 1,
    Reject = 2,
}

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum DefaultPolicy {
    Allow = 0,
    Drop = 1,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum FirewallError {
    TableFull,
    NotFound,
    InvalidId,
    PersistFailed,
    LoadFailed,
    BadRecord,
}

// ── Rule ──────────────────────────────────────────────────────────────────────
/// A single firewall rule.  All addresses are IPv4 (u32, host byte order).
/// Port ranges [lo, hi] are inclusive; 0/0 means "any port".
/// A mask of 0 (for src or dst) means "match any address".
#[derive(Copy, Clone)]
pub struct Rule {
    pub id: u32,
    pub priority: u16, // lower = higher priority (evaluated first)
    pub protocol: Protocol,
    pub action: Action,
    pub src_ip: u32,   // 0 = wildcard
    pub src_mask: u32, // prefix mask, e.g. 0xffffff00 = /24
    pub dst_ip: u32,
    pub dst_mask: u32,
    pub src_port_lo: u16,
    pub src_port_hi: u16,
    pub dst_port_lo: u16,
    pub dst_port_hi: u16,
    pub enabled: bool,
    pub comment_len: u8,
    pub comment: [u8; RULE_COMMENT_LEN],
}

impl Rule {
    pub const fn empty() -> Self {
        Self {
            id: 0,
            priority: 100,
            protocol: Protocol::Any,
            action: Action::Allow,
            src_ip: 0,
            src_mask: 0,
            dst_ip: 0,
            dst_mask: 0,
            src_port_lo: 0,
            src_port_hi: 0,
            dst_port_lo: 0,
            dst_port_hi: 0,
            enabled: false,
            comment_len: 0,
            comment: [0; RULE_COMMENT_LEN],
        }
    }

    /// Packet descriptor for evaluation.
    pub fn matches(&self, pkt: &Packet) -> bool {
        if !self.enabled {
            return false;
        }
        // Protocol
        if self.protocol != Protocol::Any && self.protocol as u8 != pkt.protocol {
            return false;
        }
        // Source address
        if self.src_mask != 0 && (pkt.src_ip & self.src_mask) != (self.src_ip & self.src_mask) {
            return false;
        }
        // Destination address
        if self.dst_mask != 0 && (pkt.dst_ip & self.dst_mask) != (self.dst_ip & self.dst_mask) {
            return false;
        }
        // Source port range
        if (self.src_port_lo != 0 || self.src_port_hi != 0)
            && (pkt.src_port < self.src_port_lo || pkt.src_port > self.src_port_hi)
        {
            return false;
        }
        // Destination port range
        if (self.dst_port_lo != 0 || self.dst_port_hi != 0)
            && (pkt.dst_port < self.dst_port_lo || pkt.dst_port > self.dst_port_hi)
        {
            return false;
        }
        true
    }

    /// Return a human-readable comment slice.
    pub fn comment_str(&self) -> &[u8] {
        &self.comment[..self.comment_len as usize]
    }
}

/// Comment of the agent's own SSH block (`agent_control::enforce_ssh_lockdown`).
pub const AGENT_SSH_LOCKDOWN_COMMENT: &[u8] = b"agent-ssh-lockdown";
const AGENT_SSH_LOCKDOWN_PRIORITY: u16 = 5;

/// How long the agent's SSH block stays (owner, 2026-12-26: it lifts by
/// itself; before, a few wrong logins closed SSH until someone was at the
/// console).  Longer than sshd's own 5 minute lockout of an address.
/// `NEXUSAI_SSH_BLOCK_SECS` bakes another time, 1 minute to 1 day.
pub const AGENT_SSH_LOCKDOWN_SECS: u64 = ssh_block_secs(option_env!("NEXUSAI_SSH_BLOCK_SECS"));

const fn ssh_block_secs(baked: Option<&str>) -> u64 {
    const DEFAULT: u64 = 900;
    let Some(text) = baked else { return DEFAULT };
    let digits = text.as_bytes();
    if digits.is_empty() || digits.len() > 5 {
        return DEFAULT;
    }
    let mut secs = 0u64;
    let mut i = 0;
    while i < digits.len() {
        if !digits[i].is_ascii_digit() {
            return DEFAULT;
        }
        secs = secs * 10 + (digits[i] - b'0') as u64;
        i += 1;
    }
    if secs < 60 || secs > 86_400 {
        return DEFAULT;
    }
    secs
}

/// The clocks of the agent's SSH blocks by rule id, in monotonic seconds.  RAM
/// only: after a restart a saved block gets its full time again.
#[derive(Copy, Clone)]
pub struct AgentSshBlockClocks {
    since: [(u32, u64); MAX_RULES],
    len: usize,
}

impl AgentSshBlockClocks {
    pub const fn new() -> Self {
        Self {
            since: [(0, 0); MAX_RULES],
            len: 0,
        }
    }

    /// The agent has just set this block: the full time from here.
    pub fn restart(&mut self, id: u32, now_sec: u64) {
        if let Some(slot) = self.since[..self.len].iter_mut().find(|s| s.0 == id) {
            slot.1 = now_sec;
        } else if self.len < MAX_RULES {
            self.since[self.len] = (id, now_sec);
            self.len += 1;
        }
    }

    /// A block that has had its time.  Only blocks in force have a clock.
    pub fn due(&mut self, rules: &[Rule], now_sec: u64) -> Option<u32> {
        let in_force = |id: u32| {
            rules
                .iter()
                .any(|r| r.id == id && r.enabled && agent_ssh_block(r).is_some())
        };
        let mut kept = 0;
        for i in 0..self.len {
            if in_force(self.since[i].0) {
                self.since[kept] = self.since[i];
                kept += 1;
            }
        }
        self.len = kept;
        for rule in rules {
            if in_force(rule.id) && self.left(rule.id, now_sec).is_none() {
                self.restart(rule.id, now_sec);
            }
        }
        let mut ids = self.since[..self.len].iter().map(|s| s.0);
        ids.find(|id| self.left(*id, now_sec) == Some(0))
    }

    /// Seconds until this block lifts.
    pub fn left(&self, id: u32, now_sec: u64) -> Option<u64> {
        let slot = self.since[..self.len].iter().find(|s| s.0 == id)?;
        Some(AGENT_SSH_LOCKDOWN_SECS.saturating_sub(now_sec.saturating_sub(slot.1)))
    }
}

/// 0 in a rule matches every port, and sshd does not listen on it: the
/// standard port instead.
fn ssh_block_port(port: u16) -> u16 {
    if port == 0 {
        22
    } else {
        port
    }
}

/// The one rule the agent adds after repeated SSH login failures.  `port` is
/// the port sshd is set to (`sshd port`), not always 22.
pub fn agent_ssh_lockdown_rule(port: u16) -> Rule {
    let port = ssh_block_port(port);
    let mut rule = Rule::empty();
    rule.priority = AGENT_SSH_LOCKDOWN_PRIORITY;
    rule.protocol = Protocol::Tcp;
    rule.action = Action::Drop;
    rule.dst_port_lo = port;
    rule.dst_port_hi = port;
    let len = AGENT_SSH_LOCKDOWN_COMMENT.len();
    rule.comment[..len].copy_from_slice(AGENT_SSH_LOCKDOWN_COMMENT);
    rule.comment_len = len as u8;
    rule
}

/// The same for one address (owner, 2026-12-26).
pub fn agent_ssh_address_rule(port: u16, ip: u32) -> Rule {
    let mut rule = agent_ssh_lockdown_rule(port);
    rule.src_ip = ip;
    rule.src_mask = u32::MAX;
    rule
}

/// What one of the agent's own SSH blocks closes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AgentSshBlock {
    pub port: u16,
    /// `None` = for everyone but the addresses of `SshAllow`.
    pub from: Option<u32>,
}

/// `None` for any other rule.  The whole rule counts, not its comment alone: a
/// person's rule that borrows the comment must not switch the default policy off.
pub fn agent_ssh_block(rule: &Rule) -> Option<AgentSshBlock> {
    let from = match (rule.src_ip, rule.src_mask) {
        (_, 0) => None,
        (ip, u32::MAX) if ip != 0 => Some(ip),
        _ => return None,
    };
    let ours = rule.comment_str() == AGENT_SSH_LOCKDOWN_COMMENT
        && rule.protocol == Protocol::Tcp
        && rule.action == Action::Drop
        && rule.dst_mask == 0
        && (rule.src_port_lo, rule.src_port_hi) == (0, 0)
        && rule.dst_port_lo != 0
        && rule.dst_port_lo == rule.dst_port_hi;
    ours.then_some(AgentSshBlock {
        port: rule.dst_port_lo,
        from,
    })
}

/// Addresses blocked one by one at the same time.  Ten that guess within an
/// hour close the whole port, so more means the count was missed.
const MAX_AGENT_SSH_ADDRESSES: usize = 16;

// ── Addresses the whole-port block leaves alone ───────────────────────────────

/// Written by `fw ssh-allow` alone (`fs_write_policy`): an address in it keeps
/// SSH while the agent has it closed for everyone else.
pub const SSH_ALLOW_PATH: &str = "/etc/agentic/ssh_allow.conf";
pub const MAX_SSH_ALLOW: usize = 8;
const SSH_ALLOW_HEAD: &str = "sshallow 1\n";
const SSH_ALLOW_END: &str = "end\n";
pub const SSH_ALLOW_FILE_MAX: usize = 32 + MAX_SSH_ALLOW * 16;

/// Never opens a rule of a person, and an address in it that guesses wrong is
/// blocked like any other.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SshAllow {
    ips: [u32; MAX_SSH_ALLOW],
    len: usize,
}

impl SshAllow {
    pub const fn new() -> Self {
        Self {
            ips: [0; MAX_SSH_ALLOW],
            len: 0,
        }
    }

    pub fn all(&self) -> &[u32] {
        &self.ips[..self.len]
    }

    /// An address one computer can have: not `0.x`, loopback, multicast or broadcast.
    pub fn is_host(ip: u32) -> bool {
        !matches!(ip >> 24, 0 | 127 | 224..=255)
    }

    /// False = not an address of a computer, or no room.
    pub fn add(&mut self, ip: u32) -> bool {
        if self.all().contains(&ip) {
            return true;
        }
        if !Self::is_host(ip) || self.len == MAX_SSH_ALLOW {
            return false;
        }
        self.ips[self.len] = ip;
        self.len += 1;
        true
    }

    pub fn remove(&mut self, ip: u32) -> bool {
        let Some(at) = self.all().iter().position(|have| *have == ip) else {
            return false;
        };
        self.ips.copy_within(at + 1..self.len, at);
        self.len -= 1;
        self.ips[self.len] = 0;
        true
    }

    pub fn render(&self, out: &mut [u8; SSH_ALLOW_FILE_MAX]) -> usize {
        let mut len = 0;
        let mut put = |text: &[u8]| {
            out[len..len + text.len()].copy_from_slice(text);
            len += text.len();
        };
        put(SSH_ALLOW_HEAD.as_bytes());
        for ip in self.all() {
            let mut text = [0u8; 16];
            let n = fmt_ipv4(*ip, &mut text);
            put(&text[..n]);
            put(b"\n");
        }
        put(SSH_ALLOW_END.as_bytes());
        len
    }

    /// The whole file or nothing: a cut one ends without `end`.
    pub fn parse(data: &[u8]) -> Option<Self> {
        let mut rest = data
            .strip_prefix(SSH_ALLOW_HEAD.as_bytes())?
            .strip_suffix(SSH_ALLOW_END.as_bytes())?;
        let mut list = Self::new();
        while !rest.is_empty() {
            let end = rest.iter().position(|b| *b == b'\n')?;
            let ip = parse_ipv4(&rest[..end])?;
            if list.all().contains(&ip) || !list.add(ip) {
                return None;
            }
            rest = &rest[end + 1..];
        }
        Some(list)
    }
}

// ── Packet descriptor ─────────────────────────────────────────────────────────
pub struct Packet {
    pub src_ip: u32,
    pub dst_ip: u32,
    pub protocol: u8,
    pub src_port: u16,
    pub dst_port: u16,
}

// ── Statistics ────────────────────────────────────────────────────────────────
#[derive(Copy, Clone)]
pub struct FirewallStats {
    pub packets_evaluated: u64,
    pub packets_allowed: u64,
    pub packets_dropped: u64,
    pub packets_rejected: u64,
    pub default_policy_hits: u64,
}

impl FirewallStats {
    const fn zero() -> Self {
        Self {
            packets_evaluated: 0,
            packets_allowed: 0,
            packets_dropped: 0,
            packets_rejected: 0,
            default_policy_hits: 0,
        }
    }
}

// ── Per-rule statistics ───────────────────────────────────────────────────────
/// Per-rule match statistics for observability.
#[derive(Copy, Clone)]
pub struct RuleStats {
    pub rule_id: u32,
    pub match_count: u64,
    pub last_match_tick: u64,
}

impl RuleStats {
    const fn zero() -> Self {
        Self {
            rule_id: 0,
            match_count: 0,
            last_match_tick: 0,
        }
    }
}

// ── Firewall table ────────────────────────────────────────────────────────────
struct FirewallTable {
    rules: [Rule; MAX_RULES],
    rule_stats: [RuleStats; MAX_RULES],
    count: usize,
    next_id: u32,
    default_policy: DefaultPolicy,
    enabled: bool,
    stats: FirewallStats,
    ssh_allow: SshAllow,
}

impl FirewallTable {
    const fn new() -> Self {
        Self {
            rules: [Rule::empty(); MAX_RULES],
            rule_stats: [RuleStats::zero(); MAX_RULES],
            count: 0,
            next_id: 1,
            default_policy: DefaultPolicy::Drop,
            enabled: true,
            stats: FirewallStats::zero(),
            ssh_allow: SshAllow::new(),
        }
    }

    // ── Rule management ───────────────────────────────────────────────────────

    fn add_rule(&mut self, mut rule: Rule) -> Result<u32, FirewallError> {
        if self.count >= MAX_RULES {
            return Err(FirewallError::TableFull);
        }
        rule.id = self.next_id;
        rule.enabled = true;
        self.next_id += 1;
        // Insert sorted by priority (bubble-in from end)
        let idx = self.count;
        self.rules[idx] = rule;
        self.rule_stats[idx] = RuleStats {
            rule_id: rule.id,
            match_count: 0,
            last_match_tick: 0,
        };
        self.count += 1;
        // Sort insertion: swap backwards until priority ordering holds
        let mut i = self.count - 1;
        while i > 0 && self.rules[i].priority < self.rules[i - 1].priority {
            self.rules.swap(i, i - 1);
            self.rule_stats.swap(i, i - 1);
            i -= 1;
        }
        Ok(rule.id)
    }

    fn remove_rule(&mut self, id: u32) -> Result<(), FirewallError> {
        let pos = self.rules[..self.count]
            .iter()
            .position(|r| r.id == id)
            .ok_or(FirewallError::NotFound)?;
        // Compact
        for i in pos..self.count - 1 {
            self.rules[i] = self.rules[i + 1];
            self.rule_stats[i] = self.rule_stats[i + 1];
        }
        self.rules[self.count - 1] = Rule::empty();
        self.rule_stats[self.count - 1] = RuleStats::zero();
        self.count -= 1;
        Ok(())
    }

    fn enable_rule(&mut self, id: u32, on: bool) -> Result<(), FirewallError> {
        self.rules[..self.count]
            .iter_mut()
            .find(|r| r.id == id)
            .map(|r| r.enabled = on)
            .ok_or(FirewallError::NotFound)
    }

    fn flush(&mut self) {
        for i in 0..self.count {
            self.rules[i] = Rule::empty();
            self.rule_stats[i] = RuleStats::zero();
        }
        self.count = 0;
    }

    /// The agent's SSH blocks are all there is.  The default policy belongs to a
    /// rule set a person made.  `net.rs` filters from the first rule on, so
    /// without this the block closed every port of the device after three
    /// wrong logins, across restarts (QEMU 2026-12-25).
    fn only_agent_ssh_lockdown(&self) -> bool {
        self.count > 0
            && self.rules[..self.count]
                .iter()
                .all(|rule| agent_ssh_block(rule).is_some())
    }

    // ── Packet evaluation ─────────────────────────────────────────────────────

    pub fn evaluate(&mut self, pkt: &Packet) -> Action {
        self.stats.packets_evaluated += 1;
        for i in 0..self.count {
            // Switched off by a person: their rules rest, the agent's SSH
            // block does not (2026-12-26).
            let block = agent_ssh_block(&self.rules[i]);
            if !self.enabled && block.is_none() {
                continue;
            }
            // Not an allow: the rules after this one still decide.
            if block.is_some_and(|b| b.from.is_none()) && self.ssh_allow.all().contains(&pkt.src_ip)
            {
                continue;
            }
            if self.rules[i].matches(pkt) {
                let action = self.rules[i].action;
                // Update per-rule statistics
                self.rule_stats[i].match_count = self.rule_stats[i].match_count.saturating_add(1);
                self.rule_stats[i].last_match_tick = aarch64::counter_value();
                match action {
                    Action::Allow => self.stats.packets_allowed += 1,
                    Action::Drop => self.stats.packets_dropped += 1,
                    Action::Reject => self.stats.packets_rejected += 1,
                }
                return action;
            }
        }
        if !self.enabled || self.only_agent_ssh_lockdown() {
            self.stats.packets_allowed += 1;
            return Action::Allow;
        }
        // Default policy
        self.stats.default_policy_hits += 1;
        match self.default_policy {
            DefaultPolicy::Allow => {
                self.stats.packets_allowed += 1;
                Action::Allow
            }
            DefaultPolicy::Drop => {
                self.stats.packets_dropped += 1;
                Action::Drop
            }
        }
    }

    // ── Serialise / Deserialise ───────────────────────────────────────────────

    /// Serialise rule table into `buf`.  Returns number of bytes written.
    fn serialise(&self, enabled: bool, buf: &mut [u8; MAX_POLICY_BYTES]) -> usize {
        // 8-byte header: magic(4) + version(1) + default_policy(1) + enabled(1) + count(1)
        buf[0] = b'F';
        buf[1] = b'W';
        buf[2] = b'R';
        buf[3] = b'L';
        buf[4] = 1; // version
        buf[5] = self.default_policy as u8;
        buf[6] = u8::from(enabled);
        buf[7] = self.count as u8;
        let mut off = 8;
        for i in 0..self.count {
            let r = &self.rules[i];
            Self::write_u32(buf, off, r.id);
            off += 4;
            Self::write_u16(buf, off, r.priority);
            off += 2;
            buf[off] = r.protocol as u8;
            off += 1;
            buf[off] = r.action as u8;
            off += 1;
            Self::write_u32(buf, off, r.src_ip);
            off += 4;
            Self::write_u32(buf, off, r.src_mask);
            off += 4;
            Self::write_u32(buf, off, r.dst_ip);
            off += 4;
            Self::write_u32(buf, off, r.dst_mask);
            off += 4;
            Self::write_u16(buf, off, r.src_port_lo);
            off += 2;
            Self::write_u16(buf, off, r.src_port_hi);
            off += 2;
            Self::write_u16(buf, off, r.dst_port_lo);
            off += 2;
            Self::write_u16(buf, off, r.dst_port_hi);
            off += 2;
            buf[off] = u8::from(r.enabled);
            off += 1;
            buf[off] = r.comment_len;
            off += 1;
            let cl = r.comment_len as usize;
            buf[off..off + cl].copy_from_slice(&r.comment[..cl]);
            off += RULE_COMMENT_LEN;
        }
        off
    }

    fn deserialise(&mut self, data: &[u8]) -> Result<(), FirewallError> {
        if data.len() < 8 {
            return Err(FirewallError::BadRecord);
        }
        if &data[0..4] != b"FWRL" {
            return Err(FirewallError::BadRecord);
        }
        // version byte data[4] — currently only 1 is supported; future versions
        // can be handled here without breaking old images.
        self.default_policy = if data[5] == 1 {
            DefaultPolicy::Drop
        } else {
            DefaultPolicy::Allow
        };
        self.enabled = data[6] != 0;
        let count = data[7] as usize;
        if count > MAX_RULES {
            return Err(FirewallError::BadRecord);
        }
        let needed = 8 + count * RULE_RECORD_BYTES;
        if data.len() < needed {
            return Err(FirewallError::BadRecord);
        }
        self.flush();
        let mut off = 8usize;
        for _ in 0..count {
            let mut r = Rule::empty();
            r.id = Self::read_u32(data, off);
            off += 4;
            r.priority = Self::read_u16(data, off);
            off += 2;
            r.protocol = match data[off] {
                6 => Protocol::Tcp,
                17 => Protocol::Udp,
                1 => Protocol::Icmp,
                _ => Protocol::Any,
            };
            off += 1;
            r.action = match data[off] {
                1 => Action::Drop,
                2 => Action::Reject,
                _ => Action::Allow,
            };
            off += 1;
            r.src_ip = Self::read_u32(data, off);
            off += 4;
            r.src_mask = Self::read_u32(data, off);
            off += 4;
            r.dst_ip = Self::read_u32(data, off);
            off += 4;
            r.dst_mask = Self::read_u32(data, off);
            off += 4;
            r.src_port_lo = Self::read_u16(data, off);
            off += 2;
            r.src_port_hi = Self::read_u16(data, off);
            off += 2;
            r.dst_port_lo = Self::read_u16(data, off);
            off += 2;
            r.dst_port_hi = Self::read_u16(data, off);
            off += 2;
            r.enabled = data[off] != 0;
            off += 1;
            r.comment_len = data[off];
            off += 1;
            let cl = (r.comment_len as usize).min(RULE_COMMENT_LEN);
            r.comment[..cl].copy_from_slice(&data[off..off + cl]);
            off += RULE_COMMENT_LEN;
            r.enabled = true; // re-validate
            if self.count < MAX_RULES {
                let idx = self.count;
                self.rule_stats[idx] = RuleStats {
                    rule_id: r.id,
                    match_count: 0,
                    last_match_tick: 0,
                };
                self.rules[idx] = r;
                self.count += 1;
            }
        }
        // Keep track of the highest id so next_id stays monotone.
        let max_id = self.rules[..self.count]
            .iter()
            .map(|r| r.id)
            .fold(0u32, |a, b| if b > a { b } else { a });
        self.next_id = max_id + 1;
        Ok(())
    }

    // ── Little-endian helpers ─────────────────────────────────────────────────
    fn write_u32(buf: &mut [u8], off: usize, v: u32) {
        buf[off] = (v & 0xff) as u8;
        buf[off + 1] = ((v >> 8) & 0xff) as u8;
        buf[off + 2] = ((v >> 16) & 0xff) as u8;
        buf[off + 3] = ((v >> 24) & 0xff) as u8;
    }
    fn write_u16(buf: &mut [u8], off: usize, v: u16) {
        buf[off] = (v & 0xff) as u8;
        buf[off + 1] = ((v >> 8) & 0xff) as u8;
    }
    fn read_u32(data: &[u8], off: usize) -> u32 {
        u32::from(data[off])
            | (u32::from(data[off + 1]) << 8)
            | (u32::from(data[off + 2]) << 16)
            | (u32::from(data[off + 3]) << 24)
    }
    fn read_u16(data: &[u8], off: usize) -> u16 {
        u16::from(data[off]) | (u16::from(data[off + 1]) << 8)
    }
}

// ── Global singleton ──────────────────────────────────────────────────────────
struct GlobalFirewall {
    table: UnsafeCell<FirewallTable>,
}
unsafe impl Sync for GlobalFirewall {}

static FIREWALL: GlobalFirewall = GlobalFirewall {
    table: UnsafeCell::new(FirewallTable::new()),
};

fn fw() -> &'static mut FirewallTable {
    unsafe { &mut *FIREWALL.table.get() }
}

// ── Hot-reload atomics ────────────────────────────────────────────────────────

/// Monotonic generation counter — incremented on every live rule modification.
/// Callers that cache rule decisions can compare against this to detect staleness.
static RULE_GENERATION: AtomicU32 = AtomicU32::new(0);

/// Set to `true` by an external signal path (e.g. inotify-equivalent, CLI)
/// to request that `check_and_reload()` re-reads the policy file on the next
/// scheduler tick.
static RELOAD_PENDING: AtomicBool = AtomicBool::new(false);

// ── Public API ────────────────────────────────────────────────────────────────

pub fn add_rule(rule: Rule) -> Result<u32, FirewallError> {
    fw().add_rule(rule)
}

pub fn remove_rule(id: u32) -> Result<(), FirewallError> {
    fw().remove_rule(id)
}

pub fn enable_rule(id: u32, on: bool) -> Result<(), FirewallError> {
    fw().enable_rule(id, on)
}

pub fn flush_rules() {
    fw().flush();
}

pub fn set_default_policy(policy: DefaultPolicy) {
    fw().default_policy = policy;
}

pub fn set_default_policy_live(policy: DefaultPolicy) -> Result<(), FirewallError> {
    fw().default_policy = policy;
    RULE_GENERATION.fetch_add(1, Ordering::AcqRel);
    save_rules_live()?;
    logging::log_security(
        aarch64::counter_value(),
        "firewall",
        "set-default-policy-live",
        "ruleset",
        LogOutcome::Success,
        match policy {
            DefaultPolicy::Allow => "default-allow",
            DefaultPolicy::Drop => "default-drop",
        },
    );
    Ok(())
}

pub fn default_policy() -> DefaultPolicy {
    fw().default_policy
}

pub fn set_enabled(on: bool) {
    fw().enabled = on;
}

pub fn set_enabled_live(on: bool) -> Result<(), FirewallError> {
    fw().enabled = on;
    RULE_GENERATION.fetch_add(1, Ordering::AcqRel);
    save_rules()?;
    logging::log_security(
        aarch64::counter_value(),
        "firewall",
        if on { "enable-live" } else { "disable-live" },
        "ruleset",
        if on {
            LogOutcome::Success
        } else {
            LogOutcome::Info
        },
        if on {
            "firewall-enabled"
        } else {
            "firewall-disabled"
        },
    );
    Ok(())
}

pub fn is_enabled() -> bool {
    fw().enabled
}

/// Something to check packets against: any rule while the firewall is on, the
/// agent's SSH block also while a person has it off.
pub fn is_filtering() -> bool {
    rule_count() > 0 && (is_enabled() || agent_ssh_lockdown_in_force())
}

/// True while the only rules are the agent's SSH blocks: the default policy
/// is not applied.
pub fn only_agent_ssh_lockdown() -> bool {
    fw().only_agent_ssh_lockdown()
}

fn agent_ssh_block_is_set(wanted: impl Fn(AgentSshBlock) -> bool) -> bool {
    let table = fw();
    table.rules[..table.count]
        .iter()
        .any(|rule| rule.enabled && agent_ssh_block(rule).is_some_and(&wanted))
}

/// The agent has this SSH port closed for everyone.
pub fn agent_ssh_lockdown_covers(port: u16) -> bool {
    let port = ssh_block_port(port);
    agent_ssh_block_is_set(|b| b == AgentSshBlock { port, from: None })
}

/// The agent has this SSH port closed for some address.
pub fn agent_ssh_address_blocked(port: u16) -> bool {
    let port = ssh_block_port(port);
    agent_ssh_block_is_set(|b| b.port == port && b.from.is_some())
}

/// A block of the agent is in the table and enabled, whatever its port.
pub fn agent_ssh_lockdown_in_force() -> bool {
    agent_ssh_block_is_set(|_| true)
}

/// Take one block of the agent away, live and saved.  Never a person's rule.
pub fn lift_agent_ssh_block(id: u32) -> Result<(), FirewallError> {
    let (rules, count) = snapshot_rules();
    let ours = |rule: &Rule| rule.id == id && agent_ssh_block(rule).is_some();
    if !rules[..count].iter().any(ours) {
        return Err(FirewallError::NotFound);
    }
    remove_rule_live(id)
}

/// Close the port sshd is set to for everyone, live and saved.
pub fn apply_agent_ssh_lockdown(port: u16) -> Result<u32, FirewallError> {
    apply_agent_ssh_block(agent_ssh_lockdown_rule(port))
}

/// Close it for one address.  `TableFull` also when too many are blocked.
pub fn apply_agent_ssh_address_block(port: u16, ip: u32) -> Result<u32, FirewallError> {
    if ip == 0 {
        return Err(FirewallError::BadRecord);
    }
    apply_agent_ssh_block(agent_ssh_address_rule(port, ip))
}

/// The same block for an earlier port goes first: nothing listens there any
/// more, and the table may be full.
fn apply_agent_ssh_block(new: Rule) -> Result<u32, FirewallError> {
    let wanted = agent_ssh_block(&new).ok_or(FirewallError::BadRecord)?;
    let (rules, count) = snapshot_rules();
    let mut present = None;
    let mut addresses = 0;
    for rule in &rules[..count] {
        match agent_ssh_block(rule) {
            Some(block) if block == wanted => present = Some((rule.id, rule.enabled)),
            Some(block) if block.from == wanted.from => remove_rule_live(rule.id)?,
            Some(block) if block.from.is_some() => addresses += 1,
            _ => {}
        }
    }
    match present {
        Some((id, true)) => Ok(id),
        Some((id, false)) => set_rule_enabled(id, true).map(|()| id),
        None if wanted.from.is_some() && addresses >= MAX_AGENT_SSH_ADDRESSES => {
            Err(FirewallError::TableFull)
        }
        None => add_rule_live(new),
    }
}

pub fn ssh_allow() -> SshAllow {
    fw().ssh_allow
}

pub fn set_ssh_allow(list: SshAllow) {
    fw().ssh_allow = list;
    // Sessions that are open are judged again.
    RULE_GENERATION.fetch_add(1, Ordering::AcqRel);
}

/// In force only once it is saved.
pub fn save_ssh_allow(list: SshAllow) -> Result<(), FirewallError> {
    let mut buf = [0u8; SSH_ALLOW_FILE_MAX];
    let len = list.render(&mut buf);
    fs::upsert_file_path(SSH_ALLOW_PATH, &buf[..len]).map_err(|_| FirewallError::PersistFailed)?;
    set_ssh_allow(list);
    Ok(())
}

/// At boot.  No file and a damaged one both mean nobody is on the list; the
/// second gets a log row.
pub fn load_ssh_allow() {
    let mut buf = [0u8; SSH_ALLOW_FILE_MAX];
    let list = match fs::read_file_path(SSH_ALLOW_PATH, &mut buf) {
        Ok(n) => SshAllow::parse(&buf[..n]),
        Err(_) => Some(SshAllow::new()),
    };
    if list.is_none() {
        logging::log_security(
            aarch64::counter_value(),
            "firewall",
            "load-ssh-allow",
            SSH_ALLOW_PATH,
            LogOutcome::Failure,
            "list-damaged-nobody-allowed",
        );
    }
    set_ssh_allow(list.unwrap_or(SshAllow::new()));
}

pub fn rule_count() -> usize {
    fw().count
}

/// Evaluate a packet against the rule table.  Returns the matching Action.
pub fn evaluate(pkt: &Packet) -> Action {
    fw().evaluate(pkt)
}

pub fn stats() -> FirewallStats {
    fw().stats
}

pub fn reset_stats() {
    fw().stats = FirewallStats::zero();
}

/// Snapshot of all active rules (returns a copy of the array and count).
pub fn snapshot_rules() -> ([Rule; MAX_RULES], usize) {
    let t = fw();
    (t.rules, t.count)
}

// ── Persistence ───────────────────────────────────────────────────────────────

/// The on/off switch as it stands in the saved file.
static SAVED_ENABLED: AtomicBool = AtomicBool::new(true);

/// Save the table and the switch, on a person's order.
pub fn save_rules() -> Result<(), FirewallError> {
    write_policy(fw().enabled)
}

/// Save after a live change of the rules.  An `fw off` nobody saved holds until
/// the restart: the agent's SSH block must not make it permanent (2026-12-26).
fn save_rules_live() -> Result<(), FirewallError> {
    write_policy(fw().enabled || SAVED_ENABLED.load(Ordering::Acquire))
}

fn write_policy(enabled: bool) -> Result<(), FirewallError> {
    let mut buf = [0u8; MAX_POLICY_BYTES];
    let len = fw().serialise(enabled, &mut buf);
    fs::upsert_file_path(POLICY_PATH, &buf[..len]).map_err(|_| FirewallError::PersistFailed)?;
    SAVED_ENABLED.store(enabled, Ordering::Release);
    Ok(())
}

pub fn load_rules() -> Result<(), FirewallError> {
    let mut buf = [0u8; MAX_POLICY_BYTES];
    let n = fs::read_file_path(POLICY_PATH, &mut buf).map_err(|_| FirewallError::LoadFailed)?;
    fw().deserialise(&buf[..n])?;
    SAVED_ENABLED.store(fw().enabled, Ordering::Release);
    Ok(())
}

// ── Hot-reload API ────────────────────────────────────────────────────────────

/// Re-read the rule policy from the filesystem without rebooting.
///
/// The table is flushed, the file is parsed, and the generation counter is
/// incremented so downstream caches know to invalidate.  Returns the number
/// of rules loaded on success.
pub fn reload_rules() -> Result<usize, FirewallError> {
    // Clear current table then load from persistent storage.
    fw().flush();
    load_rules()?;
    let count = fw().count;
    RULE_GENERATION.fetch_add(1, Ordering::AcqRel);
    logging::log_security(
        aarch64::counter_value(),
        "firewall",
        "reload-rules",
        POLICY_PATH,
        LogOutcome::Success,
        "hot-reload completed",
    );
    Ok(count)
}

/// Called periodically (e.g. from the scheduler tick handler).  If
/// `RELOAD_PENDING` has been raised — by the CLI, by a filesystem watch
/// interrupt, or by a remote management plane — this function clears the flag
/// and triggers a full `reload_rules()`.
///
/// Returns `true` if rules were actually reloaded this call.
pub fn check_and_reload() -> bool {
    if !RELOAD_PENDING.swap(false, Ordering::AcqRel) {
        return false;
    }
    if reload_rules().is_ok() {
        true
    } else {
        logging::log_security(
            aarch64::counter_value(),
            "firewall",
            "reload-rules",
            POLICY_PATH,
            LogOutcome::Failure,
            "hot-reload failed: policy parse error",
        );
        false
    }
}

/// Signal that a reload should be performed on the next `check_and_reload()` call.
/// Safe to call from interrupt context or the CLI layer.
pub fn request_reload() {
    RELOAD_PENDING.store(true, Ordering::Release);
}

/// Atomically replace the entire rule set.
///
/// New rules are written to a staging copy of the table first.  The live table
/// is then swapped in one assignment so no packet evaluation window exists with
/// a partially-populated table.  The generation counter is incremented and the
/// new policy is persisted before returning.
pub fn atomic_replace_rules(new_rules: &[Rule]) -> Result<(), FirewallError> {
    if new_rules.len() > MAX_RULES {
        return Err(FirewallError::TableFull);
    }
    let table = fw();

    // Build staging state directly into the live table but keep a snapshot of
    // the old count so we can zero out stale trailing slots atomically.
    let old_count = table.count;

    // Phase 1: write all new entries into the array slots.
    let mut staged_next_id = table.next_id;
    for (i, rule) in new_rules.iter().enumerate() {
        let mut r = *rule;
        // Assign a fresh ID only when the caller has not supplied one (id == 0).
        if r.id == 0 {
            r.id = staged_next_id;
            staged_next_id += 1;
        } else if r.id >= staged_next_id {
            staged_next_id = r.id + 1;
        }
        r.enabled = true;
        table.rules[i] = r;
        table.rule_stats[i] = RuleStats {
            rule_id: r.id,
            match_count: 0,
            last_match_tick: 0,
        };
    }

    // Phase 2: zero out any slots that the old ruleset occupied beyond the new
    // count, so the evaluate loop cannot accidentally match stale entries.
    let new_count = new_rules.len();
    for i in new_count..old_count {
        table.rules[i] = Rule::empty();
        table.rule_stats[i] = RuleStats::zero();
    }

    // Phase 3: commit count and id watermark as the "atomic" swap point.
    // Because NexusAI OS is single-core and non-preemptive at the CLI layer this
    // two-word update is uninterruptible in practice.
    table.count = new_count;
    table.next_id = staged_next_id;

    // Phase 4: sort by priority so evaluate() still gets first-match semantics.
    // Insertion sort — O(n²) but MAX_RULES = 64 so this is negligible.
    for i in 1..new_count {
        let mut j = i;
        while j > 0 && table.rules[j].priority < table.rules[j - 1].priority {
            table.rules.swap(j, j - 1);
            table.rule_stats.swap(j, j - 1);
            j -= 1;
        }
    }

    RULE_GENERATION.fetch_add(1, Ordering::AcqRel);
    save_rules_live()?;
    logging::log_security(
        aarch64::counter_value(),
        "firewall",
        "atomic-replace-rules",
        "ruleset",
        LogOutcome::Success,
        "ruleset atomically replaced",
    );
    Ok(())
}

/// Add a single rule at runtime without restarting the firewall service.
///
/// The rule is inserted into the live table in priority order, assigned the
/// next available ID, and immediately persisted.  Returns the assigned rule ID.
pub fn add_rule_live(rule: Rule) -> Result<u32, FirewallError> {
    let id = fw().add_rule(rule)?;
    RULE_GENERATION.fetch_add(1, Ordering::AcqRel);
    save_rules_live()?;
    logging::log_security(
        aarch64::counter_value(),
        "firewall",
        "add-rule-live",
        "ruleset",
        LogOutcome::Success,
        "rule added at runtime",
    );
    Ok(id)
}

/// Remove a rule by ID at runtime without restarting the firewall service.
///
/// The table is compacted in-place, the generation counter is incremented, and
/// the updated policy is persisted.
pub fn remove_rule_live(rule_id: u32) -> Result<(), FirewallError> {
    fw().remove_rule(rule_id)?;
    RULE_GENERATION.fetch_add(1, Ordering::AcqRel);
    save_rules_live()?;
    logging::log_security(
        aarch64::counter_value(),
        "firewall",
        "remove-rule-live",
        "ruleset",
        LogOutcome::Success,
        "rule removed at runtime",
    );
    Ok(())
}

/// Enable or disable a rule at runtime without restarting.
///
/// A disabled rule is skipped during packet evaluation but remains in the table
/// so it can be re-enabled cheaply.  The change is persisted immediately.
pub fn set_rule_enabled(rule_id: u32, enabled: bool) -> Result<(), FirewallError> {
    fw().enable_rule(rule_id, enabled)?;
    RULE_GENERATION.fetch_add(1, Ordering::AcqRel);
    save_rules_live()?;
    let outcome = if enabled {
        LogOutcome::Success
    } else {
        LogOutcome::Info
    };
    logging::log_security(
        aarch64::counter_value(),
        "firewall",
        if enabled {
            "enable-rule-live"
        } else {
            "disable-rule-live"
        },
        "ruleset",
        outcome,
        "rule enable state changed at runtime",
    );
    Ok(())
}

/// Return the current rule generation counter.
///
/// This value increments on every live modification (add, remove, enable/disable,
/// reload, atomic-replace).  Callers that cache decisions based on the rule table
/// should compare their cached generation against this value to detect staleness.
pub fn rule_generation() -> u32 {
    RULE_GENERATION.load(Ordering::Acquire)
}

/// Export the current rule table to an arbitrary VFS path (e.g. for backup).
///
/// Returns the number of bytes written on success.
pub fn export_rules(path: &str) -> Result<usize, FirewallError> {
    let mut buf = [0u8; MAX_POLICY_BYTES];
    let len = fw().serialise(fw().enabled, &mut buf);
    let written =
        fs::upsert_file_path(path, &buf[..len]).map_err(|_| FirewallError::PersistFailed)?;
    logging::log_security(
        aarch64::counter_value(),
        "firewall",
        "export-rules",
        // Not the path: the caller chose it.
        "rules-file",
        LogOutcome::Success,
        "rules exported",
    );
    Ok(written as usize)
}

// ── Per-rule statistics API ───────────────────────────────────────────────────

/// Return the match statistics for the rule with the given ID, or `None` if no
/// such rule exists.
pub fn rule_stats(rule_id: u32) -> Option<RuleStats> {
    let t = fw();
    for i in 0..t.count {
        if t.rules[i].id == rule_id {
            return Some(t.rule_stats[i]);
        }
    }
    None
}

/// Zero all per-rule match counters and timestamps.
///
/// Does not affect aggregate `FirewallStats`; call `reset_stats()` for those.
pub fn reset_rule_stats() {
    let t = fw();
    for i in 0..t.count {
        t.rule_stats[i].match_count = 0;
        t.rule_stats[i].last_match_tick = 0;
    }
}

// ── IP / port parsing helpers (used by the CLI layer) ─────────────────────────

/// Parse `"a.b.c.d"` into a host-byte-order u32.
pub fn parse_ipv4(s: &[u8]) -> Option<u32> {
    let mut octet = 0u32;
    let mut shift = 24i32;
    let mut ip = 0u32;
    let mut dot_count = 0u32;
    let mut has_digits = false;
    for &b in s {
        if b.is_ascii_digit() {
            octet = octet * 10 + u32::from(b - b'0');
            if octet > 255 {
                return None;
            }
            has_digits = true;
        } else if b == b'.' {
            if shift < 0 || !has_digits {
                return None;
            }
            ip |= octet << shift;
            shift -= 8;
            dot_count += 1;
            octet = 0;
            has_digits = false;
        } else {
            return None;
        }
    }
    if !has_digits || dot_count != 3 {
        return None;
    }
    ip |= octet;
    Some(ip)
}

/// Parse `"a.b.c.d/prefix"` → (ip, mask).
pub fn parse_cidr(s: &[u8]) -> Option<(u32, u32)> {
    // find '/'
    let slash = s.iter().position(|&b| b == b'/')?;
    let ip = parse_ipv4(&s[..slash])?;
    let bits = parse_decimal_u8(&s[slash + 1..])?;
    if bits > 32 {
        return None;
    }
    let mask = if bits == 0 {
        0u32
    } else {
        !0u32 << (32 - bits)
    };
    Some((ip, mask))
}

/// Parse a plain decimal u8.
pub fn parse_decimal_u8(s: &[u8]) -> Option<u8> {
    if s.is_empty() {
        return None;
    }
    let mut v = 0u32;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v * 10 + u32::from(b - b'0');
        if v > 255 {
            return None;
        }
    }
    Some(v as u8)
}

/// Parse a plain decimal u16 (e.g. port number).
pub fn parse_port(s: &[u8]) -> Option<u16> {
    if s.is_empty() {
        return None;
    }
    let mut v = 0u32;
    for &b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v * 10 + u32::from(b - b'0');
        if v > 65535 {
            return None;
        }
    }
    Some(v as u16)
}

/// Format a host-byte-order IPv4 address into `buf`.  Returns byte count.
pub fn fmt_ipv4(ip: u32, buf: &mut [u8; 16]) -> usize {
    fn write_octet(b: u8, buf: &mut [u8; 16], pos: usize) -> usize {
        let mut tmp = [0u8; 3];
        let mut t = u32::from(b);
        let mut n = 0usize;
        if t == 0 {
            tmp[0] = b'0';
            n = 1;
        }
        while t > 0 {
            tmp[n] = b'0' + (t % 10) as u8;
            n += 1;
            t /= 10;
        }
        // reverse
        let mut p = pos;
        for k in (0..n).rev() {
            buf[p] = tmp[k];
            p += 1;
        }
        p
    }
    let octets = [
        ((ip >> 24) & 0xff) as u8,
        ((ip >> 16) & 0xff) as u8,
        ((ip >> 8) & 0xff) as u8,
        (ip & 0xff) as u8,
    ];
    let mut pos = 0;
    for (i, &o) in octets.iter().enumerate() {
        pos = write_octet(o, buf, pos);
        if i < 3 {
            buf[pos] = b'.';
            pos += 1;
        }
    }
    pos
}

/// Format a port range into `buf`.  Returns byte count.
pub fn fmt_ports(lo: u16, hi: u16, buf: &mut [u8; 12]) -> usize {
    fn write_u16_dec(v: u16, buf: &mut [u8; 12], pos: usize) -> usize {
        let mut tmp = [0u8; 5];
        let mut t = u32::from(v);
        let mut n = 0;
        if t == 0 {
            tmp[0] = b'0';
            n = 1;
        }
        while t > 0 {
            tmp[n] = b'0' + (t % 10) as u8;
            n += 1;
            t /= 10;
        }
        let mut p = pos;
        for k in (0..n).rev() {
            buf[p] = tmp[k];
            p += 1;
        }
        p
    }

    if lo == 0 && hi == 0 {
        buf[0] = b'*';
        return 1;
    }
    let mut pos = write_u16_dec(lo, buf, 0);
    if lo != hi {
        buf[pos] = b'-';
        pos += 1;
        pos = write_u16_dec(hi, buf, pos);
    }
    pos
}
