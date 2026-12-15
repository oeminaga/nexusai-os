//! Host tests for the QUIC + HTTP/3 client (2026-11-16).
//!
//! `quic_packet.rs` is checked against RFC 9001 Appendix A (Initial keys,
//! client/server Initial header protection, the ChaCha20 short-header
//! packet, Retry integrity); `quic_frame.rs` by round trips and hostile
//! inputs.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/quic_packet.rs"]
mod quic_packet;

#[allow(dead_code)]
#[path = "../src/kernel/quic_frame.rs"]
mod quic_frame;

#[allow(dead_code)]
#[path = "../src/kernel/hpack_huffman.rs"]
mod hpack_huffman;
#[allow(dead_code)]
#[path = "../src/kernel/http3.rs"]
mod http3;
#[allow(dead_code)]
#[path = "../src/kernel/quic_conn.rs"]
mod quic_conn;

use quic_frame::*;
use quic_packet::*;

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

const DCID: &str = "8394c8f03e515708";

// ── varints / packet numbers ──────────────────────────────────────────────

#[test]
fn varint_rfc9000_a1_examples() {
    for (enc, val) in [
        ("c2197c5eff14e88c", 151_288_809_941_952_652u64),
        ("9d7f3e7d", 494_878_333),
        ("7bbd", 15_293),
        ("25", 37),
        ("4025", 37), // non-minimal decode is legal
    ] {
        let b = unhex(enc);
        assert_eq!(get_varint(&b), Some((val, b.len())), "{enc}");
    }
    for v in [
        0u64,
        63,
        64,
        16383,
        16384,
        (1 << 30) - 1,
        1 << 30,
        VARINT_MAX,
    ] {
        let mut out = Vec::new();
        put_varint(&mut out, v);
        assert_eq!(out.len(), varint_len(v).unwrap());
        assert_eq!(get_varint(&out), Some((v, out.len())));
    }
    assert_eq!(get_varint(&unhex("c2197c")), None, "truncated");
}

#[test]
fn packet_number_rfc9000_a2_a3() {
    // A.3 example: largest 0xa82f30ea, truncated 0x9b32 (16 bits).
    assert_eq!(decode_pn(Some(0xa82f_30ea), 0x9b32, 16), 0xa82f_9b32);
    // A.2 examples.
    assert_eq!(pn_len(0xac5c02, Some(0xabe8b3)), 2);
    assert_eq!(pn_len(0xace8fe, Some(0xabe8b3)), 3);
    assert_eq!(pn_len(0, None), 1);
}

// ── RFC 9001 A.1 keys ─────────────────────────────────────────────────────

#[test]
fn initial_keys_rfc9001_a1() {
    let (c, s) = initial_secrets(&unhex(DCID));
    assert_eq!(
        hex(&c),
        "c00cf151ca5be075ed0ebfb5c80323c42d6b7db67881289af4008f1f6c357aea"
    );
    assert_eq!(
        hex(&s),
        "3c199828fd139efd216c155ad844cc81fb82fa8d7446fa7d78be803acdda951b"
    );
    let k = SpaceKeys::client_initial(&unhex(DCID));
    assert_eq!(hex(&k.tx.key[..16]), "1f369613dd76d5467730efcbe3b1a22d");
    assert_eq!(hex(&k.tx.iv), "fa044b2f42a3fd3b46fb255c");
    assert_eq!(hex(&k.tx.hp[..16]), "9f50449e04a0e810283a1e9933adedd2");
    assert_eq!(hex(&k.rx.key[..16]), "cf3a5331653c364c88f0f379b6067e37");
    assert_eq!(hex(&k.rx.iv), "0ac1493ca1905853b0bba03e");
    assert_eq!(hex(&k.rx.hp[..16]), "c206b8d9b9f0f37644430b490eeaa314");
}

#[test]
fn client_initial_header_protection_rfc9001_a2() {
    let k = SpaceKeys::client_initial(&unhex(DCID));
    let mask =
        k.tx.hp_mask(&unhex("d1b1c98dd7689fb8ec11d242b123dc9b"))
            .unwrap();
    assert_eq!(hex(&mask), "437b9aec36");
}

/// RFC 9001 A.3: the server's Initial (ACK + CRYPTO(ServerHello)), sealed
/// with pn 1 under the server Initial keys, must produce the published
/// protected header and the first ciphertext bytes; and opening it back
/// must yield the payload.
#[test]
fn server_initial_rfc9001_a3_roundtrip() {
    let payload = unhex(
        "02000000000600405a020000560303eefce7f7b37ba1d1632e96677825ddf73988cfc79825df566dc5430b9a\
         045a1200130100002e00330024001d00209d3c940d89690b84d08a60993c144eca684d1081287c834d5349d2\
         ab4f19c34a002b00020304",
    );
    assert_eq!(payload.len(), 99);
    let k = SpaceKeys::client_initial(&unhex(DCID));
    let scid = unhex("f067a5502a4262b5");
    // The server sends pn 1 with a 2-byte encoding: largest_acked = None
    // would choose 1 byte, so force 2 with a fake far-behind ack.
    let mut pkt = seal_long(
        LongType::Initial,
        &[],
        &scid,
        &[],
        1,
        None,
        &payload,
        &k.rx,
        0,
    )
    .expect("seal");
    // Our encoder picks pn_len 1 for pn 1; the RFC example used 2.  Check the
    // round trip here, and the exact RFC header via the 2-byte path below.
    let Some(Header::Long {
        ty,
        pn_offset,
        packet_len,
        scid: got_scid,
        ..
    }) = parse_header(&pkt, 0)
    else {
        panic!("parse");
    };
    assert_eq!(ty, LongType::Initial);
    assert_eq!(got_scid, &scid[..]);
    assert_eq!(packet_len, pkt.len());
    let o = open_packet(&mut pkt, pn_offset, &k.rx, None).expect("open");
    assert_eq!(o.pn, 1);
    assert_eq!(o.payload, payload);

    // Exact RFC bytes: header c1 00000001 00 08 <scid> 00 4075 0001.
    let hdr = unhex("c1000000010008f067a5502a4262b50040750001");
    let ct = k.rx.seal(1, &hdr, &payload).unwrap();
    assert_eq!(hex(&ct[..18]), "5a482cd0991cd25b0aac406a5816b6394100");
    let mask = k.rx.hp_mask(&ct[2..18]).unwrap();
    assert_eq!(hex(&mask), "2ec0d8356a");
}

/// RFC 9001 A.5: ChaCha20-Poly1305 short-header PING packet.
#[test]
fn chacha20_short_header_rfc9001_a5() {
    let secret: [u8; 32] =
        unhex("9ac312a7f877468ebe69422748ad00a15443f18203a07d6060f688f30f21632b")
            .try_into()
            .unwrap();
    let k = PacketKeys::from_secret(Suite::ChaCha20Poly1305, &secret);
    assert_eq!(
        hex(&k.key),
        "c6d98ff3441c3fe1b2182094f69caa2ed4b716b65488960a7a984979fb23e1c8"
    );
    assert_eq!(hex(&k.iv), "e0459b3474bdd0e44a41c144");
    assert_eq!(
        hex(&k.hp),
        "25a282b9e82f06f21f488917a4fc8f1b73573685608597d0efcb076b0ab7a7a4"
    );
    assert_eq!(
        hex(&next_secret(&secret)),
        "1223504755036d556342ee9361d253421a826c9ecdf3c7148684b36b714881f9"
    );
    // pn 654360564 sent with a 3-byte encoding, empty DCID, payload PING.
    let hdr = unhex("4200bff4");
    let ct = k.seal(654_360_564, &hdr, &[0x01]).unwrap();
    let mut pkt = hdr.clone();
    pkt.extend_from_slice(&ct);
    let mask = k.hp_mask(&pkt[5..21]).unwrap();
    assert_eq!(hex(&mask), "aefefe7d03");
    pkt[0] ^= mask[0] & 0x1f;
    for i in 0..3 {
        pkt[1 + i] ^= mask[1 + i];
    }
    assert_eq!(hex(&pkt), "4cfe4189655e5cd55c41f69080575d7999c25a5bfb");

    let o = open_packet(&mut pkt, 1, &k, Some(654_360_563)).expect("open");
    assert_eq!(o.pn, 654_360_564);
    assert_eq!(o.payload, [0x01]);
}

#[test]
fn retry_integrity_rfc9001_a4() {
    let retry = unhex("ff000000010008f067a5502a4262b5746f6b656e04a265ba2eff4d829058fb3f0f2496ba");
    assert!(retry_tag_valid(&retry, &unhex(DCID)));
    let mut bad = retry.clone();
    bad[20] ^= 1;
    assert!(!retry_tag_valid(&bad, &unhex(DCID)));
    let Some(Header::Retry { token, scid, .. }) = parse_header(&retry, 0) else {
        panic!("retry parse");
    };
    assert_eq!(token, b"token");
    assert_eq!(hex(scid), "f067a5502a4262b5");
}

#[test]
fn client_initial_pads_to_1200_and_rejects_tamper() {
    let k = SpaceKeys::client_initial(&unhex(DCID));
    let pkt = seal_long(
        LongType::Initial,
        &unhex(DCID),
        &[1, 2, 3, 4],
        &[],
        0,
        None,
        &[0x01],
        &k.tx,
        MIN_INITIAL_DATAGRAM,
    )
    .unwrap();
    assert_eq!(pkt.len(), MIN_INITIAL_DATAGRAM);
    // The server side opens it with the same (client) keys.
    let Some(Header::Long { pn_offset, .. }) = parse_header(&pkt, 0) else {
        panic!()
    };
    let mut good = pkt.clone();
    let o = open_packet(&mut good, pn_offset, &k.tx, None).unwrap();
    assert_eq!(o.payload[0], 0x01);
    let mut bad = pkt;
    let last = bad.len() - 1;
    bad[last] ^= 0x80;
    assert!(open_packet(&mut bad, pn_offset, &k.tx, None).is_none());
}

#[test]
fn parse_header_rejects_garbage() {
    assert!(parse_header(&[], 8).is_none());
    assert!(parse_header(&[0x00, 1, 2], 0).is_none(), "fixed bit clear");
    // Long header with a 21-byte DCID.
    let mut b = vec![0xC0, 0, 0, 0, 1, 21];
    b.extend_from_slice(&[0u8; 30]);
    assert!(parse_header(&b, 0).is_none());
    // Length runs past the datagram.
    let b = unhex("c00000000100000044ff00");
    assert!(parse_header(&b, 0).is_none());
}

// ── frames ────────────────────────────────────────────────────────────────

#[test]
fn frames_roundtrip_and_reject_hostile_ack() {
    let ranges = vec![
        AckRange { lo: 90, hi: 100 },
        AckRange { lo: 50, hi: 60 },
        AckRange { lo: 0, hi: 3 },
    ];
    let frames = [
        Frame::Ack {
            delay: 7,
            ranges: ranges.clone(),
        },
        Frame::Crypto {
            offset: 1200,
            data: b"hello",
        },
        Frame::Stream {
            id: 0,
            offset: 0,
            fin: true,
            data: b"GET",
        },
        Frame::Stream {
            id: 4,
            offset: 99,
            fin: false,
            data: b"x",
        },
        Frame::MaxStreams {
            bidi: false,
            max: 3,
        },
        Frame::NewConnectionId {
            seq: 1,
            retire_prior_to: 0,
            cid: &[9; 8],
            reset_token: [7; 16],
        },
        Frame::ConnectionClose {
            app: false,
            code: 0x0a,
            frame_type: 0x06,
            reason: b"bad",
        },
        Frame::ConnectionClose {
            app: true,
            code: 0x100,
            frame_type: 0,
            reason: b"",
        },
        Frame::HandshakeDone,
        Frame::Ping,
    ];
    let mut buf = Vec::new();
    for f in &frames {
        f.encode(&mut buf);
    }
    assert_eq!(parse_frames(&buf).unwrap(), frames.to_vec());

    // Largest 5, first range 10: would underflow below packet 0.
    assert_eq!(
        parse_frames(&[0x02, 5, 0, 0, 10]),
        Err(FRAME_ENCODING_ERROR)
    );
    // Gap walks below zero on the second range.
    assert_eq!(
        parse_frames(&[0x02, 5, 0, 1, 1, 9, 0]),
        Err(FRAME_ENCODING_ERROR)
    );
    assert_eq!(
        parse_frames(&[0x21]),
        Err(FRAME_ENCODING_ERROR),
        "unknown type"
    );
    assert_eq!(parse_frames(&[]), Err(PROTOCOL_VIOLATION));
    assert_eq!(
        parse_frames(&[0x06, 0, 5, 1]),
        Err(FRAME_ENCODING_ERROR),
        "short crypto"
    );
}

#[test]
fn transport_params_roundtrip_and_duplicates() {
    let mut p = TransportParams::default();
    p.initial_scid = Cid::from_slice(&[1, 2, 3, 4]);
    p.max_idle_timeout = 30_000;
    p.initial_max_data = 1 << 20;
    p.initial_max_streams_bidi = 10;
    let enc = p.encode_client();
    // A client encoding decodes as a server's would (no server-only ids).
    let back = TransportParams::decode_server(&enc).unwrap();
    assert_eq!(back.initial_scid, p.initial_scid);
    assert_eq!(back.max_idle_timeout, 30_000);
    assert_eq!(back.initial_max_data, 1 << 20);
    assert_eq!(back.initial_max_streams_bidi, 10);

    let mut dup = enc.clone();
    dup.extend_from_slice(&[0x01, 0x01, 0x05]);
    assert_eq!(
        TransportParams::decode_server(&dup),
        Err(TRANSPORT_PARAMETER_ERROR)
    );
    // Unknown/GREASE ids are skipped.
    let mut grease = enc;
    grease.extend_from_slice(&[0x1b, 0x02, 0xaa, 0xbb]);
    assert!(TransportParams::decode_server(&grease).is_ok());
    // max_udp_payload_size below 1200 is invalid.
    assert!(TransportParams::decode_server(&[0x03, 0x02, 0x44, 0xb0]).is_ok());
    assert!(TransportParams::decode_server(&[0x03, 0x02, 0x40, 0x10]).is_err());
}

// ── QPACK ─────────────────────────────────────────────────────────────────

#[test]
fn qpack_rfc9204_b1_and_huffman() {
    // RFC 9204 B.1: ":path: /index.html" as a static name reference.
    let enc = http3::encode_field_section(&[(b":path", b"/index.html")]);
    assert_eq!(hex(&enc), "0000510b2f696e6465782e68746d6c");
    let dec = http3::decode_field_section(&enc).unwrap();
    assert_eq!(dec, vec![(b":path".to_vec(), b"/index.html".to_vec())]);

    // Static exact match (":status 200" = 25) and a literal name.
    let enc = http3::encode_field_section(&[(b":status", b"200"), (b"x-a", b"b")]);
    assert_eq!(hex(&enc), "0000d923782d610162");

    // Huffman value (RFC 7541 C.4.1 "www.example.com") under :authority.
    let mut sec = unhex("0000508c");
    sec.extend_from_slice(&unhex("f1e3c2e5f23a6ba0ab90f4ff"));
    let dec = http3::decode_field_section(&sec).unwrap();
    assert_eq!(dec[0].1, b"www.example.com");

    // Dynamic references are refused (we advertise capacity 0).
    assert!(
        http3::decode_field_section(&unhex("0200")).is_err(),
        "insert count"
    );
    assert!(
        http3::decode_field_section(&unhex("000080")).is_err(),
        "dynamic index"
    );
    assert!(
        http3::decode_field_section(&unhex("0000ff7f")).is_err(),
        "index past table"
    );
}

#[test]
fn alt_svc_parsing() {
    use http3::{parse_alt_svc, AltSvc};
    assert_eq!(
        parse_alt_svc(r#"h3=":443"; ma=86400"#),
        AltSvc::H3 {
            max_age_secs: 86400
        }
    );
    assert_eq!(
        parse_alt_svc(r#"h3-29=":443", h3=":443""#),
        AltSvc::H3 {
            max_age_secs: 86400
        }
    );
    assert_eq!(parse_alt_svc("clear"), AltSvc::Clear);
    // Another port or host needs its own policy decision: ignored.
    assert_eq!(parse_alt_svc(r#"h3=":8443""#), AltSvc::None);
    assert_eq!(parse_alt_svc(r#"h3="alt.example:443""#), AltSvc::None);
    assert_eq!(parse_alt_svc(r#"h2=":443""#), AltSvc::None);
    // ma is capped at a week; ma=0 means "do not use".
    assert_eq!(
        parse_alt_svc(r#"h3=":443"; ma=99999999"#),
        AltSvc::H3 {
            max_age_secs: 7 * 24 * 3600
        }
    );
    assert_eq!(parse_alt_svc(r#"h3=":443"; ma=0"#), AltSvc::None);
}
