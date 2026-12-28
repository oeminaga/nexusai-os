//! Pure half-open (SYN-RCVD) lifetime policy + selftest frame builder
//! (2026-09-29, SVC — networking-02, reliability-resilience-06).
//!
//! WHY: a SYN allocated one of the listener's `MAX_TCP_CONNS=4` slots in
//! `SynRcvd`; the SYN-ACK was never retransmitted and nothing reaped the slot,
//! so four SYNs from four spoofed sources took SSH/HTTPS/MLLP/DICOM/11073
//! down until reboot (the per-IP cap of 1 does not stop spoofing).  Now a
//! half-open slot retransmits its SYN-ACK at 1 s and 2 s and is evicted
//! 4 s later (7 s total); a SYN that finds the table full evicts the
//! OLDEST half-open slot; and the handshake-completing ACK must acknowledge
//! exactly ISS+1 (RFC 793 §3.4 — previously ANY ACK from the 4-tuple
//! completed the handshake, defeating the RFC 6528 random ISN).
//! SYN cookies are NETSTK's follow-up.
//!
//! Leaf module (`core` only) — host-mounted.

pub const SYN_RCVD_INITIAL_RTO_MS: u64 = 1_000;
pub const SYN_RCVD_MAX_RETRIES: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynRcvdAction {
    Wait,
    RetransmitSynAck { next_deadline: u64 },
    Evict,
}

fn ms_ticks(ms: u64, freq_hz: u64) -> u64 {
    let t = (u128::from(freq_hz) * u128::from(ms)) / 1000;
    if t > u128::from(u64::MAX) {
        u64::MAX
    } else {
        t as u64
    }
}

fn reached(now: u64, deadline: u64) -> bool {
    now.wrapping_sub(deadline) < (1u64 << 63)
}

/// Deadline for the `retries`-th wait: 1 s, 2 s, 4 s, …
pub fn syn_rcvd_deadline(now: u64, freq_hz: u64, retries: u8) -> u64 {
    let ms = SYN_RCVD_INITIAL_RTO_MS << u32::from(retries.min(6));
    now.wrapping_add(ms_ticks(ms, freq_hz))
}

pub fn syn_rcvd_step(now: u64, deadline: u64, retries: u8, freq_hz: u64) -> SynRcvdAction {
    if !reached(now, deadline) {
        return SynRcvdAction::Wait;
    }
    if retries >= SYN_RCVD_MAX_RETRIES {
        return SynRcvdAction::Evict;
    }
    SynRcvdAction::RetransmitSynAck {
        next_deadline: syn_rcvd_deadline(now, freq_hz, retries + 1),
    }
}

/// Whether a FIN may be taken (RFC 9293 §3.10.7.4): every byte before it has
/// arrived.  `rcv_next` is the value after this segment's payload was handled.
/// Until 2026-12-28 a FIN was taken in any order: one lost packet near the end
/// of a transfer closed the connection and the rest was never asked for again
/// (the likely cause of `response-cut-short` on the 5 Plus over Wi-Fi).
pub fn fin_in_order(seq: u32, payload_len: usize, rcv_next: u32) -> bool {
    rcv_next.wrapping_sub(seq) as usize == payload_len
}

/// Worst-case half-open lifetime (7000 ms with the defaults).
pub fn syn_rcvd_lifetime_ms() -> u64 {
    (0..=SYN_RCVD_MAX_RETRIES)
        .map(|r| SYN_RCVD_INITIAL_RTO_MS << u32::from(r))
        .sum()
}

/// `slots[i] = (is_half_open, opened_at_ticks)`; returns the oldest
/// half-open index (wrapping-safe age).
pub fn pick_half_open_victim(slots: &[(bool, u64)], now: u64) -> Option<usize> {
    let mut best: Option<(usize, u64)> = None;
    for (i, &(half_open, opened)) in slots.iter().enumerate() {
        if !half_open {
            continue;
        }
        let age = now.wrapping_sub(opened);
        if best.is_none_or(|(_, a)| age > a) {
            best = Some((i, age));
        }
    }
    best.map(|(i, _)| i)
}

/// RFC 793: in SYN-RECEIVED the only acceptable ACK acknowledges our SYN.
pub fn synack_ack_acceptable(seg_ack: u32, snd_iss: u32) -> bool {
    seg_ack == snd_iss.wrapping_add(1)
}

/// Waits after a close was sent: 0.5 s, 1 s, 2 s.
///
/// WHY (2026-12-26): a close was sent once and the slot freed at the next ACK;
/// whatever the peer still sent was then dropped without an answer, so a
/// sender in the middle of a transfer, or one whose FIN/RST got lost, waited
/// for its own timeout.  A closed connection now stays for up to 3.5 s: its
/// data is acknowledged and discarded, the FIN/RST is sent again, and later
/// segments get a reset (`reset_seq_for_unknown`).
pub const CLOSE_INITIAL_RTO_MS: u64 = 500;
pub const CLOSE_MAX_RETRIES: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseAction {
    Wait,
    Resend { next_deadline: u64 },
    Expire,
}

pub fn close_deadline(now: u64, freq_hz: u64, retries: u8) -> u64 {
    let ms = CLOSE_INITIAL_RTO_MS << u32::from(retries.min(6));
    now.wrapping_add(ms_ticks(ms, freq_hz))
}

pub fn close_step(now: u64, deadline: u64, retries: u8, freq_hz: u64) -> CloseAction {
    if !reached(now, deadline) {
        return CloseAction::Wait;
    }
    if retries >= CLOSE_MAX_RETRIES {
        return CloseAction::Expire;
    }
    CloseAction::Resend {
        next_deadline: close_deadline(now, freq_hz, retries + 1),
    }
}

/// Does `ack` cover everything up to `snd_next` (our FIN included)?
pub fn covers(ack: u32, snd_next: u32) -> bool {
    ack.wrapping_sub(snd_next) < (1 << 31)
}

/// RFC 9293 §3.10.7.1: the sequence number of the reset that answers a segment
/// for a connection we do not have.  `None` = stay silent: a reset is never
/// answered, and only a segment with an ACK says which number the peer takes.
pub fn reset_seq_for_unknown(rst: bool, has_ack: bool, seg_ack: u32) -> Option<u32> {
    (has_ack && !rst).then_some(seg_ack)
}

pub const TEST_FRAME_LEN: usize = 14 + 20 + 20;

fn csum_fold(mut sum: u32) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

fn csum_add(data: &[u8], mut sum: u32) -> u32 {
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u32::from(u16::from_be_bytes([data[i], data[i + 1]]));
        i += 2;
    }
    if i < data.len() {
        sum += u32::from(data[i]) << 8;
    }
    sum
}

/// Ethernet + IPv4 + 20-byte TCP header, valid checksums.  Used only by
/// `net::selftest_syn_rcvd` to inject spoofed segments through the normal
/// frame path.
#[allow(clippy::too_many_arguments)]
pub fn build_ipv4_tcp_frame(
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
) -> [u8; TEST_FRAME_LEN] {
    let mut f = [0u8; TEST_FRAME_LEN];
    f[0..6].copy_from_slice(&dst_mac);
    f[6..12].copy_from_slice(&src_mac);
    f[12] = 0x08;
    f[13] = 0x00;
    f[14] = 0x45;
    f[16..18].copy_from_slice(&40u16.to_be_bytes());
    f[20] = 0x40; // DF
    f[22] = 64; // TTL
    f[23] = 6; // TCP
    f[26..30].copy_from_slice(&src_ip);
    f[30..34].copy_from_slice(&dst_ip);
    let ip_ck = csum_fold(csum_add(&f[14..34], 0));
    f[24..26].copy_from_slice(&ip_ck.to_be_bytes());
    f[34..36].copy_from_slice(&src_port.to_be_bytes());
    f[36..38].copy_from_slice(&dst_port.to_be_bytes());
    f[38..42].copy_from_slice(&seq.to_be_bytes());
    f[42..46].copy_from_slice(&ack.to_be_bytes());
    f[46] = 0x50; // data offset 5 words
    f[47] = flags;
    f[48..50].copy_from_slice(&0xFFFFu16.to_be_bytes());
    let mut pseudo = csum_add(&src_ip, 0);
    pseudo = csum_add(&dst_ip, pseudo);
    pseudo += 6 + 20;
    let tcp_ck = csum_fold(csum_add(&f[34..54], pseudo));
    f[50..52].copy_from_slice(&tcp_ck.to_be_bytes());
    f
}
