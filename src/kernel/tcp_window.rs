//! Pure TCP send-window arithmetic (host-mounted by `tests/kernel_unit_tests.rs`).
//!
//! Gap review 2026-09-29 networking-v01: the sender ignored the peer's
//! advertised window, so a PACS/HL7 engine applying back-pressure was
//! overrun and, after `TCP_MAX_RETRIES` timeouts, the session was aborted as
//! "peer-unresponsive".  RFC 9293 §3.8.6 (window management), §3.10.7.4
//! (SND.WL1/WL2 update rule) and RFC 1122 §4.2.2.17 (zero-window probing:
//! a peer that keeps `ACKing` a zero window MUST NOT be timed out).
//! `https://www.rfc-editor.org/rfc/rfc9293`  `https://www.rfc-editor.org/rfc/rfc1122`
//! No window scaling or congestion window yet — both are NETSTK's
//! networking-05 and compose as `min(send_budget`, cwnd).

/// `a` precedes `b` in 32-bit sequence space.
pub fn seq_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// RFC 9293 §3.10.7.4: take SEG.WND iff SND.WL1 < SEG.SEQ, or
/// SND.WL1 == SEG.SEQ and SND.WL2 =< SEG.ACK — so a reordered old segment
/// cannot shrink the window.
pub fn should_update_window(wl1: u32, wl2: u32, seg_seq: u32, seg_ack: u32) -> bool {
    seq_lt(wl1, seg_seq) || (wl1 == seg_seq && !seq_lt(seg_ack, wl2))
}

/// RFC 9293 §3.10.7.4 precondition for a window update: the segment must be
/// acceptable (SEG.SEQ in [RCV.NXT, RCV.NXT + RCV.WND]) and its ACK must be
/// in [SND.UNA, SND.NXT].  Review 2026-09-29 (NET Important 2): without it
/// one spoofed segment with a random seq and window 0 moved SND.WL1 half the
/// sequence space ahead, and the window never reopened.
pub fn window_update_acceptable(
    snd_una: u32,
    snd_nxt: u32,
    rcv_nxt: u32,
    rcv_wnd: u32,
    seg_seq: u32,
    seg_ack: u32,
) -> bool {
    let ack_ok = !seq_lt(seg_ack, snd_una) && !seq_lt(snd_nxt, seg_ack);
    let seq_ok = seg_seq.wrapping_sub(rcv_nxt) <= rcv_wnd;
    ack_ok && seq_ok
}

/// New bytes `flush_tx` may put on the wire now.  With a zero window and
/// nothing in flight it allows exactly one byte: the zero-window probe,
/// which the retransmission timer then repeats with backoff.
pub fn send_budget(peer_wnd: u32, in_flight: usize, unsent: usize) -> usize {
    if unsent == 0 {
        return 0;
    }
    if peer_wnd == 0 {
        return usize::from(in_flight == 0);
    }
    (peer_wnd as usize).saturating_sub(in_flight).min(unsent)
}
