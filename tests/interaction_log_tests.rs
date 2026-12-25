//! Host tests for the interaction log leaf (2026-12-09, UCF LOG-007):
//! `src/kernel/interaction_log.rs` — row format, the "metadata only" field
//! rule, the line chain and its verifier, the `log io` filter, the flow
//! table that turns packets into open/close rows, and the audit mirror.

#[allow(dead_code)]
#[path = "../src/kernel/interaction_log.rs"]
mod interaction_log;

#[allow(dead_code)]
#[path = "../src/kernel/interaction_backup.rs"]
mod interaction_backup;

#[allow(dead_code)]
#[path = "../src/kernel/interaction_text.rs"]
mod interaction_text;
#[allow(dead_code)]
#[path = "../src/kernel/io_collector_pick.rs"]
mod io_collector_pick;

use interaction_log::*;
use sha2::{Digest, Sha256};

fn sha(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn llm_row() -> Record {
    let mut r = Record::new(Dir::Local, Outcome::Ok);
    r.unix_s = 1_796_800_000;
    r.tq = "ntp";
    r.up_ms = 42_000;
    r.chan = Field::new("llm-local");
    r.actor = Field::new("operator");
    r.what = Field::new("primary:qwen2.5-1.5b.nxllm");
    r.note = Field::new("done");
    r.tx = 812;
    r.rx = 96;
    r.tin = 211;
    r.tout = 24;
    r.ms = 1840;
    r.sum = 0x1a2b_3c4d;
    r
}

/// Render `n` chained rows starting from `prev`.
fn chain(n: u64, prev: LineHash) -> (Vec<String>, LineHash) {
    let mut prev = prev;
    let mut lines = Vec::new();
    for seq in 1..=n {
        let mut line = String::new();
        let mut r = llm_row();
        r.ms = seq as u32;
        prev = format_line(&mut line, seq, "2026-12-09T17:20:00Z", &r, prev, sha);
        lines.push(line);
    }
    (lines, prev)
}

#[test]
fn row_has_every_field_in_a_stable_order() {
    let mut line = String::new();
    let h = format_line(
        &mut line,
        7,
        "2026-12-09T17:20:00Z",
        &llm_row(),
        [0; 8],
        sha,
    );
    assert!(line.starts_with(
        "io seq=7 utc=2026-12-09T17:20:00Z tq=ntp up=42000 dir=local chan=llm-local peer=- \
         actor=operator what=primary:qwen2.5-1.5b.nxllm note=done rx=96 tx=812 tin=211 tout=24 \
         ms=1840 outcome=ok sum=1a2b3c4d v=2 boot=0 req=0 org=kernel prev=0000000000000000 h="
    ));
    assert_eq!(hash_of_line(&line), Some(h));
    assert_eq!(field(&line, "chan"), Some("llm-local"));
    assert_eq!(field(&line, "tout"), Some("24"));
    assert_eq!(field(&line, "absent"), None);
    assert!(line.len() <= MAX_LINE);
}

#[test]
fn longest_possible_row_fits_the_line_buffer() {
    let wide = "W".repeat(200);
    let mut r = Record::new(Dir::Local, Outcome::Denied);
    r.unix_s = u64::MAX;
    r.up_ms = u64::MAX;
    r.chan = Field::new(&wide);
    r.peer = Field::new(&wide);
    r.actor = Field::new(&wide);
    r.what = Field::new(&wide);
    r.note = Field::new(&wide);
    (r.rx, r.tx, r.tin, r.tout, r.ms, r.sum) =
        (u64::MAX, u64::MAX, u32::MAX, u32::MAX, u32::MAX, u32::MAX);
    let mut line = String::new();
    let h = format_line(&mut line, u64::MAX, &wide, &r, [0xff; 8], sha);
    assert!(line.len() <= MAX_LINE, "{} bytes", line.len());
    // Nothing was cut: the row still verifies.
    let mut v = Verifier::new(sha);
    v.feed(&line);
    assert!(v.is_ok());
    assert_eq!(v.head(), Some(h));
}

/// A field is a FORMAT guard, not a privacy filter: whatever it is handed
/// comes out bounded, with no space, `=` or control byte, so it cannot forge
/// another `key=value` or run on.  It would still show the first few words
/// of a text passed by mistake — keeping content out is the hooks' job
/// (they pass identifiers and counts only), which the QEMU gate checks with
/// a marker string in a prompt.
#[test]
fn a_field_cannot_carry_free_text_or_break_the_line() {
    let f = Field::<40>::new("Patient: Ada Lovelace, DOB 1815-12-10 outcome=ok h=00");
    assert_eq!(f.as_str(), "Patient:_Ada_Lovelace__DOB_1815-12-10_ou");
    assert!(!f.as_str().contains(' ') && !f.as_str().contains('='));
    assert_eq!(Field::<8>::new("a\nb\tc\"d").as_str(), "a_b_c_d");
    assert_eq!(Field::<8>::new("naïve").as_str(), "na__ve"); // one '_' per byte
    assert_eq!(Field::<8>::new("").as_str(), "-");
    assert_eq!(Field::<4>::new("abcdefgh").as_str(), "abcd");

    // A forged field in `what` does not become a second `outcome`.
    let mut r = llm_row();
    r.outcome = Outcome::Fail;
    r.what = Field::new("x outcome=ok");
    let mut line = String::new();
    format_line(&mut line, 1, "unset", &r, [0; 8], sha);
    assert_eq!(field(&line, "outcome"), Some("fail"));
    assert_eq!(line.matches("outcome=").count(), 1);
}

#[test]
fn chain_verifies_and_names_what_was_done_to_it() {
    let (lines, head) = chain(6, [0; 8]);
    let run = |ls: &[String]| {
        let mut v = Verifier::new(sha);
        ls.iter().for_each(|l| v.feed(l));
        v
    };
    let v = run(&lines);
    assert!(v.is_ok());
    assert_eq!((v.lines, v.head()), (6, Some(head)));

    // A changed row.
    let mut edited = lines.clone();
    edited[2] = edited[2].replace("outcome=ok", "outcome=fail");
    assert_eq!(run(&edited).first_fault, Some((3, LineFault::Hash)));

    // A removed row: the next one no longer links.
    let mut cut = lines.clone();
    cut.remove(3);
    assert_eq!(run(&cut).first_fault, Some((4, LineFault::Link)));

    // Swapped rows.
    let mut swapped = lines.clone();
    swapped.swap(1, 2);
    assert_eq!(run(&swapped).first_fault, Some((2, LineFault::Link)));

    // Something that is not a row at all.
    let mut junk = lines.clone();
    junk.insert(1, "hello".into());
    assert_eq!(run(&junk).first_fault, Some((2, LineFault::Malformed)));

    // Known limit, stated in the module doc: a cut TAIL verifies on its own
    // — only the head differs, which is what the audit-chain anchor catches.
    let v = run(&lines[..4]);
    assert!(v.is_ok());
    assert_ne!(v.head(), Some(head));
}

#[test]
fn a_rotated_file_continues_the_chain() {
    let (old, old_head) = chain(3, [0; 8]);
    let (new, _) = chain(3, old_head);
    // The new file verifies by itself (its first `prev` is the anchor) …
    let mut v = Verifier::new(sha);
    new.iter().for_each(|l| v.feed(l));
    assert!(v.is_ok());
    // … and its first row names the old file's last row.
    assert_eq!(field(&new[0], "prev"), field(old.last().unwrap(), "h"));
    assert_eq!(
        anchor_word(old_head),
        u32::from_be_bytes(old_head[..4].try_into().unwrap())
    );
}

#[test]
fn filter_matches_exact_and_substring_keys() {
    let (lines, _) = chain(1, [0; 8]);
    let line = &lines[0];
    let ok = |args: &str| Filter::parse(args).unwrap().matches(line);
    assert!(ok(""));
    assert!(ok("chan=llm-local dir=local outcome=ok actor=operator"));
    assert!(ok("what=qwen")); // substring
    assert!(!ok("chan=llm")); // exact
    assert!(!ok("chan=llm-local outcome=fail"));
    assert!(!ok("peer=10.0")); // peer is "-"
    assert_eq!(Filter::parse("chan=ssh bogus=1").err(), Some("bogus=1"));
    assert_eq!(Filter::parse("ssh").err(), Some("ssh"));
    assert_eq!(Filter::parse("chan=").err(), Some("chan="));
}

#[test]
fn ports_name_the_service() {
    assert_eq!(port_chan(PROTO_TCP, 22), "ssh");
    assert_eq!(port_chan(PROTO_TCP, 443), "https");
    assert_eq!(port_chan(PROTO_UDP, 443), "quic");
    assert_eq!(port_chan(PROTO_UDP, 53), "dns");
    assert_eq!(port_chan(PROTO_TCP, 2575), "mllp");
    assert_eq!(port_chan(PROTO_TCP, 40000), "tcp");
    assert_eq!(port_chan(PROTO_UDP, 40000), "udp");
    assert_eq!(peer_addr([10, 0, 2, 2], 51234).as_str(), "10.0.2.2:51234");
}

const PEER: [u8; 4] = [10, 0, 2, 2];

#[test]
fn inbound_tcp_flow_is_one_open_row_and_one_close_row_with_totals() {
    let mut t = FlowTable::<4>::new();
    let touch = t.open(1_000, PROTO_TCP, Dir::In, PEER, 50_000, 22);
    let open = touch.opened.unwrap().record(None);
    assert_eq!(
        (open.chan.as_str(), open.dir, open.outcome),
        ("ssh", Dir::In, Outcome::Info)
    );
    assert_eq!(
        (open.peer.as_str(), open.what.as_str(), open.note.as_str()),
        ("10.0.2.2:50000", "tcp/22", "open")
    );

    // Bytes never produce a row.
    for _ in 0..1000 {
        let touch = t.bytes(2_000, PROTO_TCP, PEER, 50_000, 22, 100, 40);
        assert!(touch.opened.is_none() && touch.evicted.is_none());
    }
    let mut closed = Vec::new();
    t.sweep(3_000, |_| Liveness::Up, |f, why| closed.push((*f, why)));
    assert!(closed.is_empty());
    t.sweep(9_000, |_| Liveness::Gone, |f, why| closed.push((*f, why)));
    assert_eq!(closed.len(), 1);
    let row = closed[0].0.record(Some(closed[0].1));
    assert_eq!((row.rx, row.tx, row.ms), (100_000, 40_000, 8_000));
    assert_eq!((row.note.as_str(), row.outcome), ("close", Outcome::Ok));
    assert_eq!(t.live(), 0);
}

#[test]
fn outbound_connect_that_never_comes_up_is_a_failure_row() {
    let mut t = FlowTable::<4>::new();
    let f = t
        .open(0, PROTO_TCP, Dir::Out, [93, 184, 216, 34], 443, 49_152)
        .opened
        .unwrap();
    assert_eq!(f.record(None).chan.as_str(), "https"); // named by the REMOTE port
    let mut closed = Vec::new();
    t.sweep(500, |_| Liveness::Pending, |f, why| closed.push((*f, why)));
    assert!(closed.is_empty());
    t.sweep(5_000, |_| Liveness::Gone, |f, why| closed.push((*f, why)));
    let row = closed[0].0.record(Some(closed[0].1));
    assert_eq!(
        (row.note.as_str(), row.outcome),
        ("no-connect", Outcome::Fail)
    );

    // The same connect that did come up closes normally.
    t.open(0, PROTO_TCP, Dir::Out, [93, 184, 216, 34], 443, 49_153);
    t.sweep(100, |_| Liveness::Up, |_, _| panic!("still up"));
    let mut why = None;
    t.sweep(200, |_| Liveness::Gone, |_, w| why = Some(w));
    assert_eq!(why, Some(CloseWhy::Closed));
}

#[test]
fn udp_exchange_opens_on_first_datagram_and_closes_when_quiet() {
    let mut t = FlowTable::<4>::new();
    // We ask (DNS query), the server answers.
    let f = t
        .bytes(0, PROTO_UDP, [10, 0, 2, 3], 53, 40_001, 0, 33)
        .opened
        .unwrap();
    assert_eq!((f.dir, f.rx, f.tx), (Dir::Out, 0, 0)); // open row has no totals
    assert_eq!(f.record(None).chan.as_str(), "dns");
    assert!(t
        .bytes(20, PROTO_UDP, [10, 0, 2, 3], 53, 40_001, 49, 0)
        .opened
        .is_none());
    let mut closed = Vec::new();
    // TCP liveness is never asked about a UDP flow.
    t.sweep(
        UDP_IDLE_MS - 1,
        |_| panic!("udp"),
        |f, w| closed.push((*f, w)),
    );
    assert!(closed.is_empty());
    t.sweep(
        20 + UDP_IDLE_MS,
        |_| panic!("udp"),
        |f, w| closed.push((*f, w)),
    );
    let row = closed[0].0.record(Some(closed[0].1));
    assert_eq!(
        (row.rx, row.tx, row.ms, row.note.as_str()),
        (49, 33, 20, "close")
    );

    // A datagram that arrives first is an inbound flow, named by OUR port.
    let f = t
        .bytes(0, PROTO_UDP, PEER, 60_000, 123, 48, 0)
        .opened
        .unwrap();
    assert_eq!((f.dir, f.record(None).chan.as_str()), (Dir::In, "ntp"));
}

#[test]
fn full_table_reports_the_quietest_flow_instead_of_losing_it() {
    let mut t = FlowTable::<2>::new();
    t.open(10, PROTO_TCP, Dir::In, PEER, 1, 22);
    t.open(20, PROTO_TCP, Dir::In, PEER, 2, 22);
    t.bytes(30, PROTO_TCP, PEER, 1, 22, 5, 0); // flow 1 is now the fresher one
    let touch = t.open(40, PROTO_TCP, Dir::In, PEER, 3, 22);
    assert_eq!(touch.evicted.unwrap().peer_port, 2);
    assert_eq!(touch.opened.unwrap().peer_port, 3);
    assert_eq!(t.live(), 2);
    // Bytes for the evicted TCP flow are counted, never turned into a flow.
    assert!(t.bytes(50, PROTO_TCP, PEER, 2, 22, 7, 0).opened.is_none());
    assert_eq!(t.unmatched, 7);
    // Re-opening a pair that is already there replaces it, no eviction.
    let touch = t.open(60, PROTO_TCP, Dir::In, PEER, 3, 22);
    assert!(touch.evicted.is_none());
    assert_eq!(t.live(), 2);
}

#[test]
fn audit_rows_that_are_interactions_are_mirrored_and_the_rest_are_not() {
    // (action number, resource) -> channel.  Numbers are audit.rs wire values.
    assert_eq!(audit_mirror(1, "ssh_login"), Some(("auth", Dir::In)));
    assert_eq!(audit_mirror(15, "mfa"), Some(("auth", Dir::In)));
    // The dispatcher writes the console row itself, with the verb.
    assert_eq!(audit_mirror(31, "console"), None);
    assert_eq!(
        audit_mirror(8, "webhook_delivery"),
        Some(("webhook", Dir::Out))
    );
    assert_eq!(audit_mirror(23, "agent_tool"), Some(("agent", Dir::Local)));
    assert_eq!(
        audit_mirror(35, "usb_export/session_start"),
        Some(("usb-export", Dir::Out))
    );
    assert_eq!(
        audit_mirror(36, "safety_link/up"),
        Some(("safety-link", Dir::In))
    );
    assert_eq!(
        audit_mirror(37, "medstream/mllp/open"),
        Some(("medstream", Dir::In))
    );
    // `medical send` (2026-12-23): one row per send, its outcome; the patient
    // query leaves the device too.  A refusal at the console exchanges nothing.
    assert_eq!(
        audit_mirror(37, "send/deliver"),
        Some(("result-send", Dir::Out))
    );
    assert_eq!(
        audit_mirror(37, "send/lookup"),
        Some(("remote-read", Dir::Out))
    );
    assert_eq!(audit_mirror(37, "send/test"), Some(("fetch", Dir::Out)));
    for quiet in [
        "send/start",
        "send/discard",
        "send/refused-role",
        "send/app-confirmed",
        "send/app-refused",
        "send/app-offered",
        "send/app-cancelled",
        "send/app-not-offered",
    ] {
        assert_eq!(audit_mirror(37, quiet), None, "{quiet}");
    }
    // `medical app` (2026-12-24): a refused call exchanged nothing.
    assert_eq!(audit_mirror(37, "app/refused-approval"), None);
    assert_eq!(audit_mirror(37, "app/refused-agent"), None);
    for action in 0..=60 {
        assert_eq!(audit_mirror(action, "refused/targets-without-a-row"), None);
    }
    for what in ["app/ask", "app/search"] {
        assert_eq!(audit_mirror(37, what), Some(("clinical", Dir::Local)));
    }
    assert_eq!(
        audit_mirror(37, "remote/app-fhir"),
        Some(("remote-read", Dir::Out))
    );
    assert_eq!(
        audit_mirror(6, "medical/app-approvals"),
        Some(("clinical", Dir::Local))
    );
    assert_eq!(
        audit_mirror(6, "medical/send-switch"),
        Some(("clinical", Dir::Local))
    );
    assert_eq!(
        audit_mirror(39, "group/leader"),
        Some(("redundancy", Dir::Local))
    );
    assert_eq!(audit_mirror(40, "detect/on"), Some(("detect", Dir::Local)));
    assert_eq!(audit_mirror(3, "dicom_file"), Some(("dicom", Dir::In)));
    assert_eq!(audit_mirror(3, "https_request"), Some(("fetch", Dir::Out)));
    assert_eq!(audit_mirror(25, "fhir_export"), Some(("export", Dir::Out)));
    // Internal bookkeeping is not an interaction.
    assert_eq!(audit_mirror(3, "llm_pack_load"), None);
    assert_eq!(audit_mirror(6, "llm_prompt_cache"), None);
    // Setting changes are mirrored by class (2026-12-09).
    assert_eq!(audit_mirror(6, "fs_acl"), Some(("config", Dir::Local)));
    assert_eq!(audit_mirror(6, "agent-control"), None);
    assert_eq!(
        audit_mirror(6, "agentic/skills"),
        Some(("agent-config", Dir::Local))
    );
    assert_eq!(audit_mirror(6, "zt_bundle"), Some(("trust", Dir::Local)));
    assert_eq!(audit_mirror(6, "cert_bundle"), Some(("trust", Dir::Local)));
    assert_eq!(
        audit_mirror(6, "medical/settings"),
        Some(("clinical", Dir::Local))
    );
    assert_eq!(
        audit_mirror(6, "driver_install"),
        Some(("driver", Dir::Local))
    );
    assert_eq!(audit_mirror(7, "rbac"), Some(("trust", Dir::Local)));
    assert_eq!(audit_mirror(29, "time"), Some(("system", Dir::Local)));
    assert_eq!(audit_mirror(30, "reset"), Some(("system", Dir::Local)));
    assert_eq!(
        audit_mirror(32, "npu_iommu_core0"),
        Some(("hardware", Dir::Local))
    );
    assert_eq!(audit_mirror(33, "app_run_start"), Some(("app", Dir::Local)));
    assert_eq!(audit_mirror(16, "el0_syscall"), None);
    // The model paths write their own, richer row — no duplicate.
    assert_eq!(audit_mirror(3, "llm_inference"), None);
    assert_eq!(audit_mirror(25, "llm_remote/openai"), None);
    assert_eq!(audit_mirror(3, "tcp_connect"), None);
    // The log's own anchor rows must never be mirrored back into it.
    assert_eq!(audit_mirror(38, AUDIT_RES_LLM_LOCAL), None);
    assert_eq!(audit_mirror(38, AUDIT_RES_ROTATE), None);

    assert_eq!(audit_anchor("llm-local"), Some(AUDIT_RES_LLM_LOCAL));
    assert_eq!(audit_anchor("llm-remote"), Some(AUDIT_RES_LLM_REMOTE));
    assert_eq!(audit_anchor("ssh"), None);
}

#[test]
fn outgoing_udp_frame_is_recognised_by_its_headers_only() {
    // Ethernet II + IPv4 (IHL 5) + UDP, DNS query shape.
    let mut f = vec![0u8; 14 + 20 + 8 + 33];
    f[12..14].copy_from_slice(&[0x08, 0x00]);
    f[14] = 0x45;
    f[14 + 9] = 17;
    f[14 + 12..14 + 16].copy_from_slice(&[10, 0, 2, 15]);
    f[14 + 16..14 + 20].copy_from_slice(&[10, 0, 2, 3]);
    f[34..36].copy_from_slice(&40_001u16.to_be_bytes());
    f[36..38].copy_from_slice(&53u16.to_be_bytes());
    f[38..40].copy_from_slice(&41u16.to_be_bytes());
    assert_eq!(
        udp_of_frame(&f),
        Some(UdpAddr {
            src_ip: [10, 0, 2, 15],
            dst_ip: [10, 0, 2, 3],
            src_port: 40_001,
            dst_port: 53,
            payload_len: 33,
        })
    );
    // IP options move the UDP header.
    let mut opt = f.clone();
    opt[14] = 0x46;
    opt.splice(34..34, [0u8; 4]);
    assert_eq!(udp_of_frame(&opt).map(|u| u.dst_port), Some(53));
    // Not UDP, not IPv4, a later fragment, or cut short: nothing.
    let mut tcp = f.clone();
    tcp[14 + 9] = 6;
    assert_eq!(udp_of_frame(&tcp), None);
    let mut arp = f.clone();
    arp[13] = 0x06;
    assert_eq!(udp_of_frame(&arp), None);
    let mut frag = f.clone();
    frag[14 + 7] = 1;
    assert_eq!(udp_of_frame(&frag), None);
    for cut in [0, 13, 33, 41] {
        assert_eq!(udp_of_frame(&f[..cut]), None);
    }
}

#[test]
fn crc_over_parts_equals_crc_over_the_joined_bytes() {
    // The standard check value for IEEE CRC32.
    assert_eq!(crc32_parts(&[b"123456789"]), 0xCBF4_3926);
    assert_eq!(crc32_parts(&[b"1234", b"", b"56789"]), 0xCBF4_3926);
    assert_eq!(crc32_parts(&[]), 0);
    assert_eq!(crc32_parts(&[b""]), 0);
}

#[test]
fn format_2_rows_carry_boot_request_and_origin_and_old_rows_still_verify() {
    let mut r = llm_row();
    r.boot = 3;
    r.req = 41;
    r.org = Origin::Agent;
    let mut new_line = String::new();
    // An old (format 1) line, built the way the first version wrote it.
    let old_body =
        "io seq=1 utc=unset tq=unset up=5 dir=in chan=ssh peer=10.0.2.2:5000 actor=kernel \
                    what=tcp:22 note=open rx=0 tx=0 tin=0 tout=0 ms=0 outcome=info sum=00000000 \
                    prev=0000000000000000";
    let d = sha(old_body.as_bytes());
    let old_h: [u8; 8] = d[..8].try_into().unwrap();
    let old_line = format!(
        "{old_body} h={}",
        old_h.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    format_line(&mut new_line, 2, "unset", &r, old_h, sha);
    assert_eq!(field(&new_line, "v"), Some("2"));
    assert_eq!(field(&new_line, "boot"), Some("3"));
    assert_eq!(field(&new_line, "req"), Some("41"));
    assert_eq!(field(&new_line, "org"), Some("agent"));
    assert_eq!(field(&old_line, "boot"), None);

    let mut v = Verifier::new(sha);
    v.feed(&old_line);
    v.feed(&new_line);
    assert!(v.is_ok(), "{:?}", v.first_fault);

    // One turn is read back by its request number.
    let f = Filter::parse("req=41 org=agent").unwrap();
    assert!(f.matches(&new_line));
    assert!(!f.matches(&old_line));
    assert!(!Filter::parse("req=4").unwrap().matches(&new_line));
    assert!(Filter::parse("boot=3").unwrap().matches(&new_line));
}

#[test]
fn console_and_step_rows_name_the_command_word_only() {
    let known = |w: &str| matches!(w, "llm" | "net" | "agent");
    assert_eq!(console_verb("llm infer what is the dose", known), "llm");
    assert_eq!(console_verb("  net status", known), "net");
    // Free text is never a verb, whatever its first word is.
    assert_eq!(console_verb("Mueller has a fever", known), "chat");
    assert_eq!(console_verb("", known), "chat");
    // A step row gets the first word of the rendered command, no argument.
    assert_eq!(step_verb("rag query firewall policy"), "rag");
    assert_eq!(step_verb(" fw status"), "fw");
    assert_eq!(step_verb(""), "");
}

#[test]
fn store_health_warns_once_per_outage_and_once_on_recovery() {
    let mut h = StoreHealth::new();
    assert_eq!(h.on_write(true), None);
    assert_eq!(h.on_write(false), Some(StoreNotice::Failed));
    assert_eq!(h.on_write(false), None);
    assert_eq!(h.on_write(false), None);
    assert!(h.failing);
    assert_eq!(h.streak, 3);
    assert_eq!(h.on_write(true), Some(StoreNotice::Recovered));
    assert!(!h.failing);
    assert_eq!(h.on_write(true), None);
    assert_eq!(h.on_write(false), Some(StoreNotice::Failed));
    assert_eq!(h.outages, 2);
}

#[test]
fn lost_rows_are_reported_once() {
    let mut l = LossLedger::new();
    assert_eq!(l.take_new(0), None);
    assert_eq!(l.take_new(5), Some(5));
    assert_eq!(l.take_new(5), None);
    assert_eq!(l.take_new(12), Some(7));
    // A counter that reads lower (it cannot, but) never reports a negative.
    assert_eq!(l.take_new(3), None);
    assert_eq!(l.take_new(13), Some(1));
}

// ── Backup region (interaction_backup.rs) ───────────────────────────────────

mod backup {
    use super::interaction_backup::*;

    fn crc(data: &[u8]) -> u32 {
        super::crc32_parts(&[data])
    }

    /// A tiny in-memory ring device.
    struct Dev {
        n: u64,
        sectors: Vec<[u8; SECTOR]>,
        fail_writes: bool,
    }

    impl Dev {
        fn new(n: u64) -> Self {
            Self {
                n,
                sectors: vec![[0u8; SECTOR]; n as usize],
                fail_writes: false,
            }
        }
        fn scan(&self) -> Scan {
            let mut scan = Scan::new();
            for (i, s) in self.sectors.iter().enumerate() {
                scan.feed(i as u64, self.n, s, crc);
            }
            scan
        }
        fn writer(&self) -> Ring {
            let scan = self.scan();
            if scan.newest == 0 {
                return Ring::resume(self.n, 0, &[]);
            }
            let s = &self.sectors[index_of(scan.newest, self.n) as usize];
            let (_, used) = decode_sector(s, crc).unwrap();
            Ring::resume(self.n, scan.newest, sector_data(s, used))
        }
        fn append(&mut self, ring: &mut Ring, bytes: &[u8]) -> bool {
            let fail = self.fail_writes;
            let sectors = &mut self.sectors;
            ring.append(bytes, 1_796_800_000, crc, |i, s| {
                if fail {
                    return false;
                }
                sectors[i as usize] = *s;
                true
            })
        }
        fn lines(&self) -> Vec<String> {
            let scan = self.scan();
            let mut out = Vec::new();
            if scan.newest == 0 {
                return out;
            }
            let from = scan.read_from(self.n);
            let mut reader = LineReader::new(from > 1);
            for seq in from..=scan.newest {
                let s = &self.sectors[index_of(seq, self.n) as usize];
                match decode_sector(s, crc) {
                    Some((got, used)) if got == seq => {
                        reader.feed(sector_data(s, used), |l| out.push(l.to_string()));
                    }
                    _ => reader.gap(),
                }
            }
            out
        }
    }

    fn line(i: usize) -> String {
        format!("io seq={i} chan=test what=row-{i:05} padding-padding-padding-padding-padding\n")
    }

    #[test]
    fn marker_is_constant_and_recognised() {
        let m = marker_sector(REGION_SECTORS);
        assert!(is_marker(&m));
        assert_eq!(&m[..8], b"NXIOBKR1");
        let mut other = m;
        other[100] = 1;
        assert!(!is_marker(&other));
        assert_eq!(base_in_kv_region(7_602_176, 786_432), 8_388_608 - 16_384);
        assert_eq!(RING_SECTORS, REGION_SECTORS - HEAD_SECTORS);
        // A collector marker names its own size; the backup check wants 8 MiB.
        let big = marker_sector(1 << 24);
        assert_eq!(marker_sectors(&big), Some(1 << 24));
        assert!(!is_marker(&big));
        assert_eq!(marker_sectors(&marker_sector(8)), None, "below the minimum");
    }

    #[test]
    fn rows_come_back_in_order_across_sector_boundaries() {
        let mut dev = Dev::new(64);
        let mut ring = dev.writer();
        let want: Vec<String> = (0..120).map(line).collect();
        for l in &want {
            assert!(dev.append(&mut ring, l.as_bytes()));
        }
        let got = dev.lines();
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(&want) {
            assert_eq!(g, w.trim_end());
        }
    }

    #[test]
    fn a_reboot_carries_on_inside_the_partly_filled_sector() {
        let mut dev = Dev::new(64);
        let mut ring = dev.writer();
        for i in 0..7 {
            dev.append(&mut ring, line(i).as_bytes());
        }
        let seq_before = ring.seq();
        // "Reboot": a new writer built from what is on the device.
        let mut ring = dev.writer();
        assert_eq!(ring.seq(), seq_before);
        for i in 7..20 {
            dev.append(&mut ring, line(i).as_bytes());
        }
        let got = dev.lines();
        assert_eq!(got.len(), 20);
        assert_eq!(got[6], line(6).trim_end());
        assert_eq!(got[7], line(7).trim_end());
    }

    #[test]
    fn a_wrapped_ring_keeps_the_newest_rows_and_whole_lines_only() {
        let mut dev = Dev::new(8);
        let mut ring = dev.writer();
        let total = 400;
        for i in 0..total {
            dev.append(&mut ring, line(i).as_bytes());
        }
        let got = dev.lines();
        assert!(!got.is_empty());
        // Newest row is there, the oldest are gone, every line is whole.
        assert_eq!(got.last().unwrap(), line(total - 1).trim_end());
        assert!(got.len() < total);
        let first: usize = got[0]
            .split(' ')
            .find_map(|t| t.strip_prefix("seq="))
            .unwrap()
            .parse()
            .unwrap();
        for (k, g) in got.iter().enumerate() {
            assert_eq!(g, line(first + k).trim_end());
        }
        // And a reboot after the wrap still continues the stream.
        let mut ring = dev.writer();
        dev.append(&mut ring, line(total).as_bytes());
        assert_eq!(dev.lines().last().unwrap(), line(total).trim_end());
    }

    #[test]
    fn a_torn_sector_costs_only_the_lines_that_touch_it() {
        let mut dev = Dev::new(64);
        let mut ring = dev.writer();
        for i in 0..60 {
            dev.append(&mut ring, line(i).as_bytes());
        }
        let whole = dev.lines().len();
        // Tear one sector in the middle of the stream.
        let scan = dev.scan();
        let victim = index_of(scan.newest - 3, 64) as usize;
        dev.sectors[victim][200] ^= 0xff;
        let got = dev.lines();
        assert!(
            got.len() < whole && got.len() >= whole - 9,
            "{} of {whole}",
            got.len()
        );
        for g in &got {
            assert!(g.starts_with("io seq=") && g.ends_with("padding"), "{g}");
        }
        assert_eq!(got.last().unwrap(), line(59).trim_end());
    }

    #[test]
    fn a_failed_write_is_reported_and_later_rows_still_land() {
        let mut dev = Dev::new(64);
        let mut ring = dev.writer();
        dev.append(&mut ring, line(0).as_bytes());
        dev.fail_writes = true;
        assert!(!dev.append(&mut ring, line(1).as_bytes()));
        dev.fail_writes = false;
        // The sector in memory still holds row 1, so the next good write
        // puts it on the device together with row 2.
        assert!(dev.append(&mut ring, line(2).as_bytes()));
        let got = dev.lines();
        assert_eq!(got.len(), 3);
        assert_eq!(got[1], line(1).trim_end());
    }

    #[test]
    fn foreign_and_blank_sectors_are_not_rows() {
        let dev = Dev::new(16);
        assert_eq!(dev.scan(), Scan::new());
        assert!(dev.lines().is_empty());
        // A valid sector at the wrong index (a ring of another size).
        let mut dev = Dev::new(16);
        dev.sectors[3] = encode_sector(21, 0, b"io seq=1 stray\n", crc);
        assert_eq!(dev.scan().valid_sectors, 0);
        // seq 0 is never written.
        dev.sectors[0] = encode_sector(0, 0, b"x\n", crc);
        assert_eq!(dev.scan().valid_sectors, 0);
        // An over-long line is dropped, the next one survives.
        let mut reader = LineReader::new(false);
        let mut out = Vec::new();
        let long = vec![b'a'; LINE_MAX + 50];
        reader.feed(&long, |l| out.push(l.to_string()));
        reader.feed(b"\nio seq=2 ok\n", |l| out.push(l.to_string()));
        assert_eq!(out, vec!["io seq=2 ok".to_string()]);
    }
}

mod raw_region_extras {
    use super::interaction_backup::*;

    fn crc(data: &[u8]) -> u32 {
        super::crc32_parts(&[data])
    }

    #[test]
    fn sector_keeps_its_write_time_and_the_crc_covers_it() {
        let mut s = encode_sector(5, 1_796_800_000, b"io seq=1 x\n", crc);
        assert_eq!(decode_sector(&s, crc), Some((5, 11)));
        assert_eq!(sector_written(&s), 1_796_800_000);
        s[20] ^= 1;
        assert_eq!(
            decode_sector(&s, crc),
            None,
            "a changed time must fail the CRC"
        );
    }

    #[test]
    fn checkpoint_round_trip_and_damage() {
        let c = encode_checkpoint(1234, 77, crc);
        assert_eq!(decode_checkpoint(&c, crc), Some((1234, 77)));
        let mut bad = c;
        bad[5] ^= 0x40;
        assert_eq!(decode_checkpoint(&bad, crc), None);
        assert_eq!(decode_checkpoint(&[0; SECTOR], crc), None);
    }

    #[test]
    fn retention_never_erases_without_a_clock_or_a_limit() {
        let day = 86_400;
        assert!(expired(1_000, 1_000 + 31 * day, 30));
        assert!(!expired(1_000, 1_000 + 29 * day, 30));
        assert!(
            !expired(0, 1_000 + 900 * day, 30),
            "written before the clock was set"
        );
        assert!(!expired(1_000, 0, 30), "no clock now");
        assert!(!expired(1_000, 1_000 + 900 * day, 0), "0 = no age limit");
        assert!(!expired(5_000, 1_000, 1), "a clock that went back");
    }

    #[test]
    fn walk_forward_finds_the_end_past_a_short_gap_only() {
        let present = |seq: u64| (1..=50).contains(&seq) && seq != 20 && seq != 21;
        assert_eq!(walk_forward(10, 1_000, present), 50);
        // A gap longer than the look-ahead ends the walk.
        let far = |seq: u64| seq <= 12 || (seq >= 12 + WALK_LOOKAHEAD + 3 && seq <= 40);
        assert_eq!(walk_forward(10, 1_000, far), 12);
        // Never more than one lap.
        assert_eq!(walk_forward(0, 16, |_| true), 16);
    }

    #[test]
    fn a_short_sector_before_a_newer_one_is_a_break() {
        assert!(breaks_after(10, 4, 5));
        assert!(!breaks_after(DATA, 4, 5), "a full sector continues");
        assert!(!breaks_after(10, 5, 5), "the newest is being filled");
    }

    #[test]
    fn ring_newest_tracks_the_last_sector_with_data() {
        let mut ring = Ring::resume(32, 0, &[]);
        assert_eq!(ring.newest(), 0);
        ring.append(&[b'a'; DATA], 0, crc, |_, _| true);
        assert_eq!(ring.newest(), 1, "a full sector moves the writer on");
        ring.append(b"b", 0, crc, |_, _| true);
        assert_eq!(ring.newest(), 2);
    }
}

mod text_capture {
    use super::interaction_text::*;

    #[test]
    fn default_is_metadata_only() {
        let s = Settings::DEFAULT;
        for c in TextChan::ALL {
            assert!(!s.captures(c));
        }
    }

    #[test]
    fn level_three_on_all_channels_round_trips_through_the_file() {
        let mut s = Settings::DEFAULT;
        s.set_level("3").unwrap();
        s.set_retention("90").unwrap();
        for c in TextChan::ALL {
            assert!(s.captures(c));
        }
        let mut text = String::new();
        s.write(&mut text);
        assert_eq!(text, "level=3\nchannels=all\nretention_days=90\nend\n");
        assert_eq!(Settings::parse(&text, Settings::DEFAULT), Ok(s));
    }

    #[test]
    fn channel_lists_and_refusals() {
        let mut s = Settings::DEFAULT;
        s.set_level("3").unwrap();
        s.set_channels("model,agent").unwrap();
        assert!(s.captures(TextChan::Model));
        assert!(!s.captures(TextChan::Console));
        let mut out = String::new();
        s.write_channels(&mut out);
        assert_eq!(out, "model,agent");
        assert!(s.set_channels("model,payload").is_err());
        assert!(s.set_level("2").is_err());
        assert!(s.set_retention("3651").is_err());
        assert!(s.set_retention("-1").is_err());
    }

    #[test]
    fn a_settings_file_cut_short_is_refused_whole() {
        let base = Settings::DEFAULT;
        assert!(Settings::parse("level=3\nchannels=all\n", base).is_err());
        assert!(Settings::parse("level=3\nend\nlevel=1\n", base).is_err());
        assert!(Settings::parse("level=3\nbogus=1\nend\n", base).is_err());
        assert_eq!(Settings::parse("end\n", base), Ok(base));
    }

    #[test]
    fn parts_and_line_kinds() {
        assert_eq!(parts_for(0), 1);
        assert_eq!(parts_for(PART_PLAIN), 1);
        assert_eq!(parts_for(PART_PLAIN + 1), 2);
        assert_eq!(parts_for(10 * TEXT_MAX), TEXT_MAX.div_ceil(PART_PLAIN));
        assert!(is_text_line("tx boot=1 req=0 ch=model"));
        assert!(is_text_line("txkey boot=1 p=1/3 d="));
        assert!(!is_text_line("io seq=1 v=2"));
    }

    #[test]
    fn longest_text_line_fits_the_ring_reader() {
        let mut line = String::new();
        text_header(
            &mut line,
            u32::MAX,
            u32::MAX,
            TextChan::Console,
            "command",
            u64::MAX,
            TEXT_MAX,
            9_999,
            9_999,
            u64::MAX,
        );
        line.push_str(" d=");
        base64(&mut line, &[0xff; PART_PLAIN + 16]);
        assert!(
            line.len() < super::interaction_backup::LINE_MAX,
            "{}",
            line.len()
        );
        let mut key = String::new();
        key_header(&mut key, u32::MAX, 3, 3);
        key.push_str(" d=");
        base64(&mut key, &[0; KEY_PART]);
        assert!(
            key.len() < super::interaction_backup::LINE_MAX,
            "{}",
            key.len()
        );
    }

    #[test]
    fn base64_matches_the_standard() {
        for (raw, want) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
        ] {
            let mut out = String::new();
            base64(&mut out, raw);
            assert_eq!(out, want);
        }
    }

    #[test]
    fn store_flag_rises_once_and_clears_with_the_time_held() {
        let mut f = StoreFlag::new();
        assert_eq!(f.update(true, 10), None);
        assert_eq!(f.update(false, 100), Some(FlagEvent::Raised));
        assert_eq!(f.update(false, 200), None);
        assert_eq!(
            f.update(true, 1_100),
            Some(FlagEvent::Cleared { held_ms: 1_000 })
        );
        assert_eq!(f.update(false, 2_000), Some(FlagEvent::Raised));
        assert_eq!(f.times, 2);
    }
}

/// Security review 2026-12-09: level-3 capture must never seal a sign-in.
/// Every privileged verb takes `--by <user> <password> <code>`; an agent
/// step or journal reason can carry one past the console's own filter.
mod text_secret_guard {
    use super::interaction_text::carries_sign_in;

    #[test]
    fn a_sign_in_anywhere_in_the_parts_is_refused() {
        assert!(carries_sign_in(&[
            b"medstream enable mllp --by admin pw 123456"
        ]));
        assert!(carries_sign_in(&[
            b"agent package install x",
            b" --by a b 1"
        ]));
        assert!(carries_sign_in(&[b"step: rec export a\t--by a b 1"]));
        // Split across two parts.
        assert!(carries_sign_in(&[b"x --", b"by a"]));
        assert!(carries_sign_in(&[b"user add bob secret"]));
        assert!(carries_sign_in(&[b"llm remote key sk-abc"]));
        assert!(carries_sign_in(&[b"wifi configure net pw"]));
        assert!(carries_sign_in(&[b"group key 00ff"]));
    }

    #[test]
    fn ordinary_text_passes() {
        assert!(!carries_sign_in(&[b"net status"]));
        assert!(!carries_sign_in(&[b"what is the bypass ratio"]));
        assert!(!carries_sign_in(&[b"show me the user guide"]));
    }
}

/// Collector device choice (2026-12-09): `io_collector_pick`.
mod collector_pick {
    use super::io_collector_pick::*;

    const KEY: [u8; KEY_ID_LEN] = [7; KEY_ID_LEN];

    #[test]
    fn marker_round_trip_and_refusals() {
        let m = marker(4096, &KEY);
        assert_eq!(judge(&m, 2048, Some(1 << 20), &KEY), Verdict::Marked(4096));
        assert_eq!(
            judge(&m, 2048, Some(1 << 20), &[0; KEY_ID_LEN]),
            Verdict::ForeignKey
        );
        assert_eq!(judge(&m, 2048, Some(2048 + 4095), &KEY), Verdict::TooLarge);
        assert_eq!(judge(&m, 2048, None, &KEY), Verdict::TooLarge);
        assert_eq!(
            judge(&[0; SECTOR], 2048, Some(1 << 20), &KEY),
            Verdict::Unmarked
        );
        let small = marker(MIN_SECTORS - 1, &KEY);
        assert_eq!(judge(&small, 0, Some(1 << 20), &KEY), Verdict::Unmarked);
        let mut junk = m;
        junk[400] = 1;
        assert_eq!(judge(&junk, 0, Some(1 << 20), &KEY), Verdict::Unmarked);
        // The backup marker (version 2) is never taken for a collector.
        let mut v2 = m;
        v2[8..12].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(judge(&v2, 0, Some(1 << 20), &KEY), Verdict::Unmarked);
        // An overflowing base + size is refused, not wrapped.
        assert_eq!(
            judge(&m, u64::MAX - 10, Some(u64::MAX), &KEY),
            Verdict::TooLarge
        );
    }

    #[test]
    fn marker_bytes_match_the_host_tool() {
        // tools/iolog_tool.py collector_marker(): magic, <IQ version sectors, key id.
        let m = marker(8192, &KEY);
        assert_eq!(&m[0..8], b"NXIOBKR1");
        assert_eq!(&m[8..12], &3u32.to_le_bytes());
        assert_eq!(&m[12..20], &8192u64.to_le_bytes());
        assert_eq!(&m[20..36], &KEY);
        assert!(m[36..].iter().all(|&b| b == 0));
    }

    #[test]
    fn order_parsing() {
        assert_eq!(order(None), (Dev::ALL, 3));
        assert_eq!(order(Some("")), (Dev::ALL, 3));
        let (o, n) = order(Some("emmc, boot,emmc,floppy"));
        assert_eq!(&o[..n], &[Dev::Emmc, Dev::Boot]);
    }

    #[test]
    fn pick_prefers_order_and_skips_failed() {
        let v = [
            Verdict::Marked(100),
            Verdict::Marked(200),
            Verdict::Unmarked,
        ];
        let order = Dev::ALL;
        assert_eq!(pick(&order, &v, &[false; 3]), Some((Dev::Nvme, 100)));
        assert_eq!(
            pick(&order, &v, &[true, false, false]),
            Some((Dev::Emmc, 200))
        );
        assert_eq!(pick(&order, &v, &[true, true, false]), None);
        let foreign = [Verdict::ForeignKey, Verdict::Marked(200), Verdict::Absent];
        assert_eq!(pick(&order, &foreign, &[false; 3]), Some((Dev::Emmc, 200)));
        assert_eq!(pick(&[Dev::Boot], &v, &[false; 3]), None);
    }

    #[test]
    fn failover_needs_consecutive_refusals() {
        let mut f = Failover::new();
        assert!(!f.record(false));
        assert!(!f.record(false));
        assert!(!f.record(true));
        assert!(!f.record(false));
        assert!(!f.record(false));
        assert!(f.record(false));
    }
}

/// A collector-failover break line restarts the chain only in a raw-region
/// verifier; in the log file it is a fault (security review 2026-12-09).
mod verifier_breaks {
    use super::*;

    fn rows() -> Vec<String> {
        chain(3, [0; 8]).0
    }

    #[test]
    fn break_only_in_regions() {
        let r = rows();
        // Row 1 missing behind a break: the region verifier restarts there.
        let lines = [r[0].as_str(), "iobreak from=nvme", r[2].as_str()];
        let mut v = Verifier::for_region(sha);
        for l in lines {
            v.feed(l);
        }
        assert!(v.is_ok());
        assert_eq!(v.breaks, 1);
        // The same lines in the log file: the break is not a row.
        let mut f = Verifier::new(sha);
        for l in lines {
            f.feed(l);
        }
        assert!(!f.is_ok());
        assert_eq!(f.breaks, 0);
    }
}

// 2026-12-11: every write fault has a repair, and damage is never written over.
#[test]
fn write_fault_repairs() {
    use interaction_log::{repair_for, Repair, WriteFault};
    assert_eq!(repair_for(WriteFault::Missing), Repair::Recreate);
    assert_eq!(repair_for(WriteFault::Full), Repair::Rotate);
    assert_eq!(repair_for(WriteFault::NotReady), Repair::Retry);
    assert_eq!(repair_for(WriteFault::Other), Repair::Retry);
    assert_eq!(repair_for(WriteFault::Damaged), Repair::Hold);
    for f in [
        WriteFault::Missing,
        WriteFault::Full,
        WriteFault::NotReady,
        WriteFault::Damaged,
        WriteFault::Other,
    ] {
        assert!(!f.label().is_empty());
    }
}
