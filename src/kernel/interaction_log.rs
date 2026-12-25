//! Interaction log — pure leaf (2026-12-09; UCF LOG-007, HIPAA §164.312(b),
//! SOC 2 CC7.2, ISO 27001 A.8.15).
//!
//! One uniform METADATA row per exchange between the device and anything
//! outside it — a language model (local or remote), a network peer, the
//! operator console, a USB device, a sensor — so "who talked to what, when,
//! how much and with what result" has one answer in one file
//! (`/var/log/interaction.log`, glue in `interaction_svc.rs`).
//!
//! NEVER content.  The same discipline as the audit chain ("hash, never
//! data") and the speech path (transcripts are never audited): a prompt, an
//! answer, a payload or a file name may carry patient information, so a row
//! holds sizes, counts, durations, a peer address, a model name and a CRC32
//! of the payload — nothing a reader could reconstruct text from.  That is
//! a rule for the HOOKS: they pass identifiers and counts, never a payload.
//! [`Field`] is only the format guard behind it (bounded, small ASCII set).
//!
//! The file is self-chained: each line ends in `prev=<h of the line before>
//! h=<first 8 bytes of SHA-256 over the line up to here>`, so an edited,
//! removed or reordered line is found by [`Verifier`] (`log io verify`).
//! Truncating the tail is NOT detectable from the file alone — the glue
//! therefore writes the line hash of every language-model row and of every
//! rotation into the audit chain (`AuditAction::Interaction`).
//!
//! No allocation on the record path: [`Record`] is plain data with inline
//! fields, so a row can be queued from any task context and formatted later
//! by the flush in the main loop.

use core::fmt::Write as _;

/// Direction, from the device's point of view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// The outside world reached the device (inbound connection, console
    /// command, a sensor that answered).
    In,
    /// The device reached out (outbound connection, remote model call).
    Out,
    /// Stayed on the device (local model inference, agent tool run).
    Local,
}

impl Dir {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
            Self::Local => "local",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Completed.
    Ok,
    /// Attempted and failed.
    Fail,
    /// Refused by a policy.
    Denied,
    /// A progress row (a flow that opened; totals follow in its close row).
    Info,
}

impl Outcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Fail => "fail",
            Self::Denied => "denied",
            Self::Info => "info",
        }
    }
}

/// On whose behalf a row was written (`org=`, row format 2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The kernel itself (flows, device events, mirrored audit rows that no
    /// request caused).
    Kernel,
    /// A line a person typed at the console or over SSH.
    Operator,
    /// Model-authored work: a plan step, a delegated script, a tool call.
    Agent,
}

impl Origin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kernel => "kernel",
            Self::Operator => "operator",
            Self::Agent => "agent",
        }
    }
}

/// Row format version written as `v=`.  2 (2026-12-09) added `v=`, `boot=`,
/// `req=` and `org=` between `sum=` and `prev=`; rows without `v=` are
/// format 1.  Readers look fields up by key ([`field`]) and the chain check
/// hashes the line as text, so both formats verify in one file.
pub const ROW_FORMAT: u32 = 2;

/// A short text field kept inline.  Only `[A-Za-z0-9._:/@+-]` survives; any
/// other byte (space, `=`, quotes, control and non-ASCII bytes) becomes `_`,
/// so a field cannot break the `key=value` line format and is bounded in
/// length.  Not a privacy filter — callers pass identifiers only.  Empty
/// reads as `-`.
#[derive(Clone, Copy)]
pub struct Field<const N: usize> {
    len: u8,
    buf: [u8; N],
}

impl<const N: usize> Field<N> {
    pub const fn empty() -> Self {
        Self {
            len: 0,
            buf: [0; N],
        }
    }

    pub fn new(text: &str) -> Self {
        let mut f = Self::empty();
        f.push_str(text);
        f
    }

    pub fn push_str(&mut self, text: &str) {
        for &b in text.as_bytes() {
            if usize::from(self.len) >= N || usize::from(self.len) >= 255 {
                return;
            }
            let keep = b.is_ascii_alphanumeric()
                || matches!(b, b'.' | b'_' | b':' | b'/' | b'@' | b'+' | b'-');
            self.buf[usize::from(self.len)] = if keep { b } else { b'_' };
            self.len += 1;
        }
    }

    pub fn as_str(&self) -> &str {
        if self.len == 0 {
            return "-";
        }
        // Only ASCII bytes are ever stored (see `push_str`).
        core::str::from_utf8(&self.buf[..usize::from(self.len)]).unwrap_or("-")
    }
}

impl<const N: usize> core::fmt::Write for Field<N> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.push_str(s);
        Ok(())
    }
}

/// One interaction.  Counters are from the device's point of view: `rx` =
/// bytes the device received (for a model: the answer), `tx` = bytes it
/// sent (for a model: the prompt); `tin` / `tout` = prompt / generated
/// tokens where a model reports them.
#[derive(Clone, Copy)]
pub struct Record {
    /// Unix seconds when the row was recorded; 0 = wall clock not set.
    pub unix_s: u64,
    /// Quality of `unix_s` as the event log prints it (`unset`, `ntp`, …).
    pub tq: &'static str,
    /// Milliseconds since boot when the row was recorded.
    pub up_ms: u64,
    pub dir: Dir,
    pub outcome: Outcome,
    /// What kind of exchange: `llm-local`, `llm-remote`, `ssh`, `https`,
    /// `dns`, `console`, `usb`, `auth`, … (see [`port_chan`], [`audit_mirror`]).
    pub chan: Field<16>,
    /// The other side: `ip:port`, a host name, `vid:pid`, or `-`.
    pub peer: Field<48>,
    /// Who on the device side: `operator`, `agent`, `kernel`, `user<N>`.
    pub actor: Field<16>,
    /// The thing used or done: model name, event name, audit resource.
    pub what: Field<40>,
    /// Short reason or phase: `open`, `close`, an error code.
    pub note: Field<24>,
    pub rx: u64,
    pub tx: u64,
    pub tin: u32,
    pub tout: u32,
    /// Duration in milliseconds (0 when it does not apply).
    pub ms: u32,
    /// CRC32 of the payload or event detail — never the payload.
    pub sum: u32,
    /// Boot number (1 = first boot this file saw); with `seq` and `up` it
    /// orders rows written before the wall clock was set.
    pub boot: u32,
    /// Request number: every row one operator line caused carries the same
    /// value (the console row, the model call, each plan step).  0 = none.
    pub req: u32,
    pub org: Origin,
}

impl Record {
    pub const fn new(dir: Dir, outcome: Outcome) -> Self {
        Self {
            unix_s: 0,
            tq: "unset",
            up_ms: 0,
            dir,
            outcome,
            chan: Field::empty(),
            peer: Field::empty(),
            actor: Field::empty(),
            what: Field::empty(),
            note: Field::empty(),
            rx: 0,
            tx: 0,
            tin: 0,
            tout: 0,
            ms: 0,
            sum: 0,
            boot: 0,
            req: 0,
            org: Origin::Kernel,
        }
    }
}

/// Bytes of the line hash kept on each line.
pub const HASH_BYTES: usize = 8;
pub type LineHash = [u8; HASH_BYTES];
/// SHA-256, supplied by the caller so the leaf stays dependency-free.
pub type Sha256Fn = fn(&[u8]) -> [u8; 32];

/// Longest line [`format_line`] can produce (fields are bounded).
pub const MAX_LINE: usize = 512;

fn hex16(h: LineHash, out: &mut impl core::fmt::Write) {
    for b in h {
        let _ = write!(out, "{b:02x}");
    }
}

/// Render one row.  `utc` is `rec.unix_s` as the event log prints it
/// (`unset` when there is no wall clock).  Returns the line hash to pass as
/// `prev` for the next row.
pub fn format_line(
    out: &mut impl core::fmt::Write,
    seq: u64,
    utc: &str,
    rec: &Record,
    prev: LineHash,
    sha: Sha256Fn,
) -> LineHash {
    let mut body = LineBuf::new();
    let _ = write!(
        body,
        "io seq={seq} utc={} tq={} up={} dir={} chan={} peer={} actor={} what={} note={} \
         rx={} tx={} tin={} tout={} ms={} outcome={} sum={:08x} v={ROW_FORMAT} boot={} req={} \
         org={} prev=",
        Field::<24>::new(utc).as_str(),
        Field::<12>::new(rec.tq).as_str(),
        rec.up_ms,
        rec.dir.as_str(),
        rec.chan.as_str(),
        rec.peer.as_str(),
        rec.actor.as_str(),
        rec.what.as_str(),
        rec.note.as_str(),
        rec.rx,
        rec.tx,
        rec.tin,
        rec.tout,
        rec.ms,
        rec.outcome.as_str(),
        rec.sum,
        rec.boot,
        rec.req,
        rec.org.as_str(),
    );
    hex16(prev, &mut body);
    let h = line_hash(body.as_bytes(), sha);
    let _ = out.write_str(body.as_str());
    let _ = out.write_str(" h=");
    hex16(h, out);
    h
}

fn line_hash(body: &[u8], sha: Sha256Fn) -> LineHash {
    let d = sha(body);
    let mut h = [0u8; HASH_BYTES];
    h.copy_from_slice(&d[..HASH_BYTES]);
    h
}

/// Fixed line buffer (no allocation).
struct LineBuf {
    len: usize,
    buf: [u8; MAX_LINE],
}

impl LineBuf {
    const fn new() -> Self {
        Self {
            len: 0,
            buf: [0; MAX_LINE],
        }
    }
    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(self.as_bytes()).unwrap_or("")
    }
}

impl core::fmt::Write for LineBuf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(MAX_LINE - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// The value of `key` on a rendered line (`None` when absent).
pub fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split(' ').find_map(|tok| {
        let (k, v) = tok.split_once('=')?;
        (k == key).then_some(v)
    })
}

fn parse_hash(hex: &str) -> Option<LineHash> {
    if hex.len() != HASH_BYTES * 2 {
        return None;
    }
    let mut h = [0u8; HASH_BYTES];
    for (i, slot) in h.iter_mut().enumerate() {
        *slot = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(h)
}

/// The `h=` of a rendered line — what the next line's `prev=` must equal.
pub fn hash_of_line(line: &str) -> Option<LineHash> {
    parse_hash(field(line, "h")?)
}

/// What is wrong with a line, if anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineFault {
    /// Not an interaction row, or `prev=` / `h=` missing or malformed.
    Malformed,
    /// The line's content does not match its own `h=` (edited).
    Hash,
    /// `prev=` is not the hash of the line before (removed, inserted or
    /// reordered).
    Link,
}

/// Walks a file's lines in order and checks the chain.  The first line's
/// `prev=` is taken as the anchor (it names a line in the rotated-out file).
pub struct Verifier {
    sha: Sha256Fn,
    last: Option<LineHash>,
    pub lines: u32,
    /// 1-based number of the first faulty line and what was wrong.
    pub first_fault: Option<(u32, LineFault)>,
    /// Chain restarts at a `BREAK_PREFIX` line (a collector that took over
    /// from another device holds no rows of the time in between).  Always
    /// reported: a restart is a place where rows may be missing, and the
    /// chain is not keyed, so anyone able to write the medium could add one.
    /// Accepted only by a raw-region verifier (`for_region`); in the log
    /// file a break line is a fault.  Callers check the count against the
    /// `collector-switch` rows of the complete log file.
    pub breaks: u32,
    allow_breaks: bool,
}

/// A raw-region line that says the rows before it and after it are not
/// adjacent (2026-12-09, collector failover): `iobreak from=<dev>`.
pub const BREAK_PREFIX: &str = "iobreak ";

impl Verifier {
    pub const fn new(sha: Sha256Fn) -> Self {
        Self {
            sha,
            last: None,
            lines: 0,
            first_fault: None,
            breaks: 0,
            allow_breaks: false,
        }
    }

    /// Verifier for a raw region, where a collector failover may have left
    /// a break line.
    pub const fn for_region(sha: Sha256Fn) -> Self {
        let mut v = Self::new(sha);
        v.allow_breaks = true;
        v
    }

    pub fn feed(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        if self.allow_breaks && line.starts_with(BREAK_PREFIX) {
            self.breaks += 1;
            self.last = None;
            return;
        }
        self.lines += 1;
        let fault = self.check(line);
        if let (Some(f), None) = (fault, self.first_fault) {
            self.first_fault = Some((self.lines, f));
        }
    }

    fn check(&mut self, line: &str) -> Option<LineFault> {
        let Some((body, tail)) = line.rsplit_once(" h=") else {
            return Some(LineFault::Malformed);
        };
        let (Some(h), Some(prev)) = (parse_hash(tail), field(body, "prev").and_then(parse_hash))
        else {
            return Some(LineFault::Malformed);
        };
        if !body.starts_with("io seq=") {
            return Some(LineFault::Malformed);
        }
        let linked = self.last.is_none_or(|l| l == prev);
        // Carry on from this line's own hash either way, so one fault is
        // reported once instead of on every later line.
        self.last = Some(h);
        if line_hash(body.as_bytes(), self.sha) != h {
            return Some(LineFault::Hash);
        }
        if !linked {
            return Some(LineFault::Link);
        }
        None
    }

    pub const fn is_ok(&self) -> bool {
        self.first_fault.is_none()
    }

    /// Hash of the last line seen (the head the audit chain can be compared to).
    pub const fn head(&self) -> Option<LineHash> {
        self.last
    }
}

/// `log io` filter: every given key must match.  `chan`, `dir`, `outcome`,
/// `actor`, `req`, `boot` and `org` match exactly; `peer`, `what` and `note`
/// match as substrings.  `req=<n>` is how one whole turn is read back.
#[derive(Clone, Copy, Default)]
pub struct Filter<'a> {
    pub chan: Option<&'a str>,
    pub dir: Option<&'a str>,
    pub outcome: Option<&'a str>,
    pub actor: Option<&'a str>,
    pub peer: Option<&'a str>,
    pub what: Option<&'a str>,
    pub note: Option<&'a str>,
    pub req: Option<&'a str>,
    pub boot: Option<&'a str>,
    pub org: Option<&'a str>,
}

impl<'a> Filter<'a> {
    /// Parse `key=value` tokens.  `Err` names the token that is not one.
    pub fn parse(args: &'a str) -> Result<Self, &'a str> {
        let mut f = Self::default();
        for tok in args.split(' ').filter(|t| !t.is_empty()) {
            let Some((k, v)) = tok.split_once('=') else {
                return Err(tok);
            };
            if v.is_empty() {
                return Err(tok);
            }
            let slot = match k {
                "chan" => &mut f.chan,
                "dir" => &mut f.dir,
                "outcome" => &mut f.outcome,
                "actor" => &mut f.actor,
                "peer" => &mut f.peer,
                "what" => &mut f.what,
                "note" => &mut f.note,
                "req" => &mut f.req,
                "boot" => &mut f.boot,
                "org" => &mut f.org,
                _ => return Err(tok),
            };
            *slot = Some(v);
        }
        Ok(f)
    }

    pub fn matches(&self, line: &str) -> bool {
        let exact =
            |key: &str, want: Option<&str>| want.is_none_or(|w| field(line, key) == Some(w));
        let part = |key: &str, want: Option<&str>| {
            want.is_none_or(|w| field(line, key).is_some_and(|v| v.contains(w)))
        };
        exact("chan", self.chan)
            && exact("dir", self.dir)
            && exact("outcome", self.outcome)
            && exact("actor", self.actor)
            && part("peer", self.peer)
            && part("what", self.what)
            && part("note", self.note)
            && exact("req", self.req)
            && exact("boot", self.boot)
            && exact("org", self.org)
    }
}

pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;

/// Channel label for a transport flow, from the SERVICE port (the local port
/// of an inbound flow, the remote port of an outbound one).  A label only —
/// the port itself is in `peer` / `what`; an unknown port is `tcp` / `udp`.
pub const fn port_chan(proto: u8, service_port: u16) -> &'static str {
    match (proto, service_port) {
        (PROTO_TCP, 22) => "ssh",
        (PROTO_TCP, 80) => "http",
        (PROTO_TCP, 443) => "https",
        (PROTO_UDP, 443) => "quic",
        (PROTO_TCP, 8443) => "fhir",
        (PROTO_TCP, 2575) => "mllp",
        (PROTO_TCP, 11112) => "dicom",
        (PROTO_TCP, 11073) => "ieee11073",
        (PROTO_TCP, 50051) => "grpc",
        (_, 53) => "dns",
        (PROTO_UDP, 67 | 68) => "dhcp",
        (PROTO_UDP, 123) => "ntp",
        (PROTO_UDP, 5353) => "mdns",
        (PROTO_TCP, _) => "tcp",
        (PROTO_UDP, _) => "udp",
        _ => "net",
    }
}

/// `a.b.c.d:port` into a field.
pub fn peer_addr(ip: [u8; 4], port: u16) -> Field<48> {
    let mut f = Field::empty();
    let _ = write!(f, "{}.{}.{}.{}:{port}", ip[0], ip[1], ip[2], ip[3]);
    f
}

/// Addressing of a UDP datagram inside an Ethernet II / IPv4 frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UdpAddr {
    pub src_ip: [u8; 4],
    pub dst_ip: [u8; 4],
    pub src_port: u16,
    pub dst_port: u16,
    pub payload_len: usize,
}

/// Read the addressing of an outgoing frame if it is IPv4 UDP (first
/// fragment or unfragmented); `None` for anything else or a short frame.
/// Looks at header fields only, never the payload.
pub fn udp_of_frame(frame: &[u8]) -> Option<UdpAddr> {
    const ETH: usize = 14;
    if frame.len() < ETH + 20 || frame[12..14] != [0x08, 0x00] {
        return None;
    }
    let ip = &frame[ETH..];
    let ihl = usize::from(ip[0] & 0x0f) * 4;
    let frag_offset = u16::from_be_bytes([ip[6], ip[7]]) & 0x1fff;
    if ip[0] >> 4 != 4 || ihl < 20 || ip[9] != PROTO_UDP || frag_offset != 0 {
        return None;
    }
    let udp = ip.get(ihl..ihl + 8)?;
    let udp_len = usize::from(u16::from_be_bytes([udp[4], udp[5]]));
    Some(UdpAddr {
        src_ip: [ip[12], ip[13], ip[14], ip[15]],
        dst_ip: [ip[16], ip[17], ip[18], ip[19]],
        src_port: u16::from_be_bytes([udp[0], udp[1]]),
        dst_port: u16::from_be_bytes([udp[2], udp[3]]),
        payload_len: udp_len.saturating_sub(8),
    })
}

// ── Transport flows ─────────────────────────────────────────────────────────

/// Seconds without a datagram after which a UDP flow is reported closed.
pub const UDP_IDLE_MS: u64 = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Liveness {
    /// TCP: handshake not finished yet.
    Pending,
    Up,
    /// No live connection with this address pair any more.
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseWhy {
    /// TCP connection ended / UDP flow went quiet.
    Closed,
    /// TCP connection never came up.
    NoConnect,
    /// Pushed out to make room for a newer flow (totals up to that moment).
    Evicted,
}

/// One TCP connection or UDP exchange, keyed by peer address + local port.
#[derive(Clone, Copy, Debug)]
pub struct Flow {
    pub proto: u8,
    pub dir: Dir,
    pub peer: [u8; 4],
    pub peer_port: u16,
    pub local_port: u16,
    pub rx: u64,
    pub tx: u64,
    pub first_ms: u64,
    pub last_ms: u64,
    /// TCP: the connection reached the established state at least once.
    pub was_up: bool,
}

impl Flow {
    /// The port that names the service (see [`port_chan`]).
    pub const fn service_port(&self) -> u16 {
        match self.dir {
            Dir::Out => self.peer_port,
            _ => self.local_port,
        }
    }

    fn same(&self, proto: u8, peer: [u8; 4], peer_port: u16, local_port: u16) -> bool {
        self.proto == proto
            && self.peer == peer
            && self.peer_port == peer_port
            && self.local_port == local_port
    }

    /// The row for this flow: `phase` = `open` (outcome Info) or the close
    /// reason with totals and duration.
    pub fn record(&self, close: Option<CloseWhy>) -> Record {
        let outcome = match close {
            None => Outcome::Info,
            Some(CloseWhy::NoConnect) => Outcome::Fail,
            Some(_) => Outcome::Ok,
        };
        let mut r = Record::new(self.dir, outcome);
        r.chan = Field::new(port_chan(self.proto, self.service_port()));
        r.peer = peer_addr(self.peer, self.peer_port);
        r.actor = Field::new("kernel");
        let _ = write!(
            r.what,
            "{}/{}",
            if self.proto == PROTO_TCP {
                "tcp"
            } else {
                "udp"
            },
            self.local_port
        );
        r.note = Field::new(match close {
            None => "open",
            Some(CloseWhy::Closed) => "close",
            Some(CloseWhy::NoConnect) => "no-connect",
            Some(CloseWhy::Evicted) => "evicted",
        });
        if close.is_some() {
            r.rx = self.rx;
            r.tx = self.tx;
            r.ms = u32::try_from(self.last_ms.saturating_sub(self.first_ms)).unwrap_or(u32::MAX);
        }
        r
    }
}

/// What [`FlowTable::open`] / [`FlowTable::bytes`] did.
#[derive(Clone, Copy, Debug, Default)]
pub struct Touch {
    /// A new flow started (write its `open` row).
    pub opened: Option<Flow>,
    /// A flow was pushed out to make room (write its close row).
    pub evicted: Option<Flow>,
}

/// Fixed table of live flows.  Turns per-packet / per-buffer accounting into
/// two rows per flow (open, close with totals) instead of a row per packet.
pub struct FlowTable<const N: usize> {
    slots: [Option<Flow>; N],
    /// TCP byte counts that matched no flow (accounting only, never a row).
    pub unmatched: u64,
}

impl<const N: usize> Default for FlowTable<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> FlowTable<N> {
    pub const fn new() -> Self {
        Self {
            slots: [None; N],
            unmatched: 0,
        }
    }

    pub fn live(&self) -> usize {
        self.slots.iter().flatten().count()
    }

    fn find(&mut self, proto: u8, peer: [u8; 4], pport: u16, lport: u16) -> Option<&mut Flow> {
        self.slots
            .iter_mut()
            .flatten()
            .find(|f| f.same(proto, peer, pport, lport))
    }

    fn insert(&mut self, flow: Flow) -> Touch {
        let mut touch = Touch {
            opened: Some(flow),
            evicted: None,
        };
        if let Some(slot) = self.slots.iter_mut().find(|s| s.is_none()) {
            *slot = Some(flow);
            return touch;
        }
        // Full: the flow that has been quiet longest makes room.
        let Some(slot) = self
            .slots
            .iter_mut()
            .min_by_key(|s| s.as_ref().map_or(0, |f| f.last_ms))
        else {
            touch.opened = None; // N == 0
            return touch;
        };
        touch.evicted = slot.replace(flow);
        touch
    }

    /// A TCP connection started (`Dir::Out`: SYN sent; `Dir::In`: accepted).
    /// A stale entry with the same address pair is replaced silently.
    pub fn open(
        &mut self,
        now_ms: u64,
        proto: u8,
        dir: Dir,
        peer: [u8; 4],
        peer_port: u16,
        local_port: u16,
    ) -> Touch {
        let flow = Flow {
            proto,
            dir,
            peer,
            peer_port,
            local_port,
            rx: 0,
            tx: 0,
            first_ms: now_ms,
            last_ms: now_ms,
            was_up: dir == Dir::In,
        };
        if let Some(existing) = self.find(proto, peer, peer_port, local_port) {
            *existing = flow;
            return Touch {
                opened: Some(flow),
                evicted: None,
            };
        }
        self.insert(flow)
    }

    /// Account bytes.  An unknown UDP pair starts a flow (direction = who
    /// spoke first); unknown TCP bytes are only counted in `unmatched`.
    #[allow(clippy::too_many_arguments)] // proto + address triple + two counters; a key struct would only move them
    pub fn bytes(
        &mut self,
        now_ms: u64,
        proto: u8,
        peer: [u8; 4],
        peer_port: u16,
        local_port: u16,
        rx: u64,
        tx: u64,
    ) -> Touch {
        if let Some(f) = self.find(proto, peer, peer_port, local_port) {
            f.rx = f.rx.saturating_add(rx);
            f.tx = f.tx.saturating_add(tx);
            f.last_ms = now_ms;
            return Touch::default();
        }
        if proto != PROTO_UDP {
            self.unmatched = self.unmatched.saturating_add(rx + tx);
            return Touch::default();
        }
        let mut touch = self.insert(Flow {
            proto,
            dir: if tx > 0 { Dir::Out } else { Dir::In },
            peer,
            peer_port,
            local_port,
            rx,
            tx,
            first_ms: now_ms,
            last_ms: now_ms,
            was_up: true,
        });
        // The open row carries no totals; keep what `insert` stored.
        if let Some(o) = touch.opened.as_mut() {
            o.rx = 0;
            o.tx = 0;
        }
        touch
    }

    /// Close what has ended: a TCP flow whose connection is `Gone`, a UDP
    /// flow quiet for [`UDP_IDLE_MS`].  `alive` is asked about TCP flows only.
    pub fn sweep(
        &mut self,
        now_ms: u64,
        mut alive: impl FnMut(&Flow) -> Liveness,
        mut closed: impl FnMut(&Flow, CloseWhy),
    ) {
        for slot in &mut self.slots {
            let Some(f) = slot.as_mut() else { continue };
            let why = if f.proto == PROTO_TCP {
                match alive(f) {
                    Liveness::Pending => None,
                    Liveness::Up => {
                        f.was_up = true;
                        None
                    }
                    Liveness::Gone if f.was_up => Some(CloseWhy::Closed),
                    Liveness::Gone => Some(CloseWhy::NoConnect),
                }
            } else if now_ms.saturating_sub(f.last_ms) >= UDP_IDLE_MS {
                Some(CloseWhy::Closed)
            } else {
                None
            };
            if let Some(why) = why {
                if f.proto == PROTO_TCP {
                    f.last_ms = now_ms;
                }
                closed(f, why);
                *slot = None;
            }
        }
    }
}

// ── Audit-chain mirror ──────────────────────────────────────────────────────

/// `AuditAction` values (append-only wire numbers, see `audit.rs`) that are
/// an exchange with the outside world or a model acting on the device, and
/// the channel / direction their mirror row gets.  `None` = not an
/// interaction (internal bookkeeping), or one that has its own richer row
/// (`llm*` resources: the model paths record tokens and timing themselves).
pub fn audit_mirror(action: u8, resource: &str) -> Option<(&'static str, Dir)> {
    let has = |prefixes: &[&str]| prefixes.iter().any(|p| resource.starts_with(p));
    // The count of a script's refused calls that got no row each
    // (`refusals::MORE_TARGETS`): nothing was exchanged, whatever the action.
    if resource == "refused/targets-without-a-row" {
        return None;
    }
    match action {
        // AuthAttempt/Success/Failure, session and MFA lifecycle.
        0..=2 | 10..=15 | 26..=28 => Some(("auth", Dir::In)),
        // ConfigChange (2026-12-09, "log everything"): the resource is a
        // static class name (`agentic/skills`, `zt_bundle`, `hipaa_mode`),
        // never a value, so the row says WHAT kind of setting changed.
        // `llm*` stays out for the same reason as below.
        // `agent-control` is the agent journal's own bookkeeping row: the
        // journal hook in the console already writes the action
        // (`chan=agent`).  An `llm*` export (25) is the remote model path.
        6 if has(&["llm", "agent-control"]) => None,
        6 if has(&["agentic/"]) => Some(("agent-config", Dir::Local)),
        6 if has(&[
            "zt_",
            "cert_bundle",
            "server_pin",
            "peer_pin",
            "tls_identity",
            "user_store",
            "keystore",
            "master_key",
            "miot",
            // A saved Bluetooth pairing is a trust decision (2026-12-19).
            "bluetooth/bond",
        ]) =>
        {
            Some(("trust", Dir::Local))
        }
        6 if has(&["medical/", "medstream"]) => Some(("clinical", Dir::Local)),
        6 if has(&["driver_"]) => Some(("driver", Dir::Local)),
        6 => Some(("config", Dir::Local)),
        // RoleChange.
        7 => Some(("trust", Dir::Local)),
        // TimeSet, SystemReset.
        29 | 30 => Some(("system", Dir::Local)),
        // IommuFault: hardware health.
        32 => Some(("hardware", Dir::Local)),
        // AppRun start / end.
        33 => Some(("app", Dir::Local)),
        // DataRead / DataWrite / DataDelete: only the remote-facing surfaces.
        3..=5 => {
            if has(&["llm", "tcp_connect"]) {
                None
            } else if has(&["sftp"]) {
                Some(("sftp", Dir::In))
            } else if has(&["fhir", "patient"]) {
                Some(("fhir", Dir::In))
            } else if has(&["dicom"]) {
                Some(("dicom", Dir::In))
            } else if has(&["hl7", "mllp"]) {
                Some(("mllp", Dir::In))
            } else if has(&["phd", "ieee11073"]) {
                Some(("ieee11073", Dir::In))
            } else if has(&["https", "weather", "grpc", "ota", "cert"]) {
                Some(("fetch", Dir::Out))
            } else {
                None
            }
        }
        8 => Some(("webhook", Dir::Out)),
        17 => Some(("net-deny", Dir::Out)),
        18 => Some(("dlp", Dir::Out)),
        // Agent request / tool created, reused, rejected, run, removed; the
        // world model's decision on an agent plan (41).
        19..=24 | 41 => Some(("agent", Dir::Local)),
        25 if has(&["llm"]) => None,
        25 => Some(("export", Dir::Out)),
        // ConsoleCommand (31) is not mirrored: the dispatcher writes its
        // own row with the verb (`interaction_svc::console_command`).
        34 => Some(("hw-bus", Dir::Out)),
        35 => Some(("usb-export", Dir::Out)),
        36 => Some(("safety-link", Dir::In)),
        // Patient data read by a remote FHIR client (`fhir_uscore_svc`):
        // it LEAVES the device, unlike a script taking a received message.
        // `fhir/smart/<reason>` = such a read refused (`smart_rs_svc`).
        37 if has(&["fhir/patient-data", "fhir/smart"]) => Some(("fhir-read", Dir::Out)),
        37 if has(&["dicom/worklist"]) => Some(("dicom-worklist", Dir::Out)),
        // A clinician's agent session: its look-ups have their own rows.
        37 if has(&["remote/session"]) => Some(("clinical", Dir::Local)),
        // Asked of a hospital's server (`med_remote_svc`): the search leaves.
        37 if has(&["remote/"]) => Some(("remote-read", Dir::Out)),
        // `medical send` (`med_send_svc`, 2026-12-23): one row per send, its
        // outcome.  Looking the patient up leaves the device too; the row
        // before each connection and a refusal at the console say nothing
        // more.
        37 if has(&["send/deliver"]) => Some(("result-send", Dir::Out)),
        37 if has(&["send/lookup"]) => Some(("remote-read", Dir::Out)),
        37 if has(&["send/test"]) => Some(("fetch", Dir::Out)),
        37 if has(&["send/"]) => None,
        // An app or the agent was refused before anything was asked or sent
        // (`med_app_svc`, 2026-12-24).
        37 if has(&["app/refused", "app/limits"]) => None,
        // One question or raw look-up of an approved app; what is asked of the
        // server has its own rows.
        37 if has(&["app/ask", "app/search"]) => Some(("clinical", Dir::Local)),
        37 if has(&["dicom/retrieve"]) => Some(("dicom-retrieve", Dir::Out)),
        37 => Some(("medstream", Dir::In)),
        // Redundancy group (39): leader changes, fences and peers lost or
        // back are exchanges with the other members of the group.
        39 => Some(("redundancy", Dir::Local)),
        // Real-time detection (40): the detector switched on or off (the
        // session's counts follow in `interaction_svc::detect_session`).
        40 => Some(("detect", Dir::Local)),
        _ => None,
    }
}

/// The name a console row may carry for a command line: the verb when it is
/// one of the device's own command words, else `chat` — a line that is not
/// a command is free text and its first word could be anything a person
/// typed.  `known` is the dispatcher's command-name test.
pub fn console_verb(line: &str, known: impl Fn(&str) -> bool) -> &str {
    let verb = line.trim_start().split(' ').next().unwrap_or("");
    if !verb.is_empty() && known(verb) {
        verb
    } else {
        "chat"
    }
}

/// The name a plan / skill / workflow step row may carry: the first word of
/// the rendered command (its arguments may hold values).
pub fn step_verb(cmd: &str) -> &str {
    cmd.trim_start().split(' ').next().unwrap_or("")
}

/// Health of the persistent store, driven by the result of each write.
/// Why a write to the log file failed, by what can be done about it
/// (2026-12-11, operator: "cover all possible errors").  The glue maps each
/// file-system error onto one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteFault {
    /// The file (or `/var/log`) is gone: deleted, or a rotation that renamed
    /// it away and then failed to create the new one.
    Missing,
    /// No room: no free blocks, inodes or directory entries, or the file hit
    /// its size limit.
    Full,
    /// The file system is not mounted / has no backend yet.
    NotReady,
    /// The file system reports damage.  Writing more could make it worse.
    Damaged,
    /// Anything else (a path or programming error): nothing to repair here.
    Other,
}

/// What the writer does about a fault before its next attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repair {
    /// Create `/var/log` and an empty log file, then retry at once.
    Recreate,
    /// Rotate (the previous generation is deleted, which frees its space),
    /// then retry at once.
    Rotate,
    /// Keep the rows and retry on the retry clock.
    Retry,
    /// Keep the rows and do NOT write until the operator has looked: the
    /// retry clock only reports.
    Hold,
}

pub fn repair_for(f: WriteFault) -> Repair {
    match f {
        WriteFault::Missing => Repair::Recreate,
        WriteFault::Full => Repair::Rotate,
        WriteFault::NotReady | WriteFault::Other => Repair::Retry,
        WriteFault::Damaged => Repair::Hold,
    }
}

impl WriteFault {
    pub fn label(self) -> &'static str {
        match self {
            WriteFault::Missing => "missing",
            WriteFault::Full => "full",
            WriteFault::NotReady => "not-ready",
            WriteFault::Damaged => "damaged",
            WriteFault::Other => "other",
        }
    }
}

/// One notice per transition, so a dead card warns once, not per row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoreNotice {
    /// A write failed after the store had been working.
    Failed,
    /// A write succeeded after one or more failures.
    Recovered,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StoreHealth {
    pub failing: bool,
    /// Writes that failed in the current outage.
    pub streak: u32,
    /// Outages since boot.
    pub outages: u32,
}

impl StoreHealth {
    pub const fn new() -> Self {
        Self {
            failing: false,
            streak: 0,
            outages: 0,
        }
    }

    pub fn on_write(&mut self, ok: bool) -> Option<StoreNotice> {
        match (ok, self.failing) {
            (true, true) => {
                self.failing = false;
                self.streak = 0;
                Some(StoreNotice::Recovered)
            }
            (true, false) => None,
            (false, was) => {
                self.failing = true;
                self.streak = self.streak.saturating_add(1);
                if was {
                    None
                } else {
                    self.outages = self.outages.saturating_add(1);
                    Some(StoreNotice::Failed)
                }
            }
        }
    }
}

/// Rows lost since the last loss row: `total` is the running count of rows
/// that never reached a store; returns how many are new, once.
#[derive(Clone, Copy, Debug, Default)]
pub struct LossLedger {
    reported: u64,
}

impl LossLedger {
    pub const fn new() -> Self {
        Self { reported: 0 }
    }

    pub fn take_new(&mut self, total: u64) -> Option<u64> {
        let new = total.saturating_sub(self.reported);
        self.reported = total.max(self.reported);
        (new > 0).then_some(new)
    }
}

/// Resource name of the audit row that anchors a language-model line.
pub const AUDIT_RES_LLM_LOCAL: &str = "io/llm-local";
pub const AUDIT_RES_LLM_REMOTE: &str = "io/llm-remote";
/// Resource name of the audit row written when the file rotates.
pub const AUDIT_RES_ROTATE: &str = "io/rotate";

/// Audit resource for a row's channel (`None` = the row gets no audit row).
pub fn audit_anchor(chan: &str) -> Option<&'static str> {
    match chan {
        "llm-local" => Some(AUDIT_RES_LLM_LOCAL),
        "llm-remote" => Some(AUDIT_RES_LLM_REMOTE),
        _ => None,
    }
}

/// IEEE 802.3 CRC32 over the concatenation of `parts`, without building the
/// concatenation (a remote vision call's parts include a multi-megabyte
/// image).  Same value as `crypto::crc32` over the joined bytes, which is
/// what the matching audit rows carry.
pub fn crc32_parts(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in parts.iter().flat_map(|p| p.iter()) {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Low 32 bits of a line hash — the audit row's `data_hash`.
pub const fn anchor_word(h: LineHash) -> u32 {
    u32::from_be_bytes([h[0], h[1], h[2], h[3]])
}
