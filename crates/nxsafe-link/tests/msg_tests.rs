//! Message payload codec tests (safety-link plan Task 3).

use nxsafe_link::msg::*;
use nxsafe_link::LinkError;

const ALARM: AlarmEntry<'static> = AlarmEntry {
    alarm_id: 3,
    signal_idx: 7,
    priority: 3,
    flags: 0b001,
    onset_ms: 123_456,
    text: "ASYSTOLE",
};
const NUMERIC: NumericEntry<'static> = NumericEntry {
    signal_idx: 1,
    part: 0xFF,
    quality: 0,
    value_x10: 720,
    text: "72",
    unit: "bpm",
};

// The host has no way to pause, acknowledge or confirm: no such type exists.
#[test]
fn type_table_is_exactly_the_spec() {
    let known: Vec<u8> = (0u8..=255)
        .filter(|b| MsgType::from_u8(*b).is_some())
        .collect();
    assert_eq!(
        known,
        [0x01, 0x02, 0x03, 0x04, 0x10, 0x11, 0x12, 0x13, 0x14, 0x20, 0x21, 0x22, 0x23]
    );
    for b in known {
        assert_eq!(MsgType::from_u8(b).unwrap() as u8, b);
    }
}

#[test]
fn direction_split() {
    for b in [0x02, 0x04, 0x10, 0x11, 0x12, 0x13, 0x14] {
        assert!(MsgType::from_u8(b).unwrap().sent_by_mcu(), "{b:#x}");
    }
    for b in [0x01, 0x03, 0x20, 0x21, 0x22, 0x23] {
        assert!(!MsgType::from_u8(b).unwrap().sent_by_mcu(), "{b:#x}");
    }
    for b in [0x01, 0x02, 0x03, 0x04] {
        assert!(MsgType::from_u8(b).unwrap().is_handshake());
    }
    assert!(!MsgType::AlarmState.is_handshake());
}

#[test]
fn alarm_state_round_trip() {
    let e = [
        ALARM,
        AlarmEntry {
            alarm_id: 9,
            signal_idx: 0xFFFF,
            priority: 1,
            flags: 0b100,
            onset_ms: 5,
            text: "ECG LEADS OFF",
        },
    ];
    let mut buf = [0u8; 600];
    let n = encode_alarm_state(42, 90, 2, &e, &mut buf).unwrap();
    let Message::AlarmState(a) = decode(MsgType::AlarmState, &buf[..n]).unwrap() else {
        panic!()
    };
    assert_eq!(
        (
            a.alarm_seq,
            a.audio_pause_remaining_s,
            a.total_active,
            a.count
        ),
        (42, 90, 2, 2)
    );
    assert!(a.entries().eq(e.iter().copied()));
}

#[test]
fn numerics_round_trip() {
    let e = [
        NUMERIC,
        NumericEntry {
            signal_idx: 14,
            part: 2,
            quality: 3,
            value_x10: i32::MIN,
            text: "---",
            unit: "mmHg",
        },
    ];
    let mut buf = [0u8; 600];
    let n = encode_numerics(77, &e, &mut buf).unwrap();
    let Message::Numerics(m) = decode(MsgType::Numerics, &buf[..n]).unwrap() else {
        panic!()
    };
    assert_eq!((m.block_seq, m.count), (77, 2));
    assert!(m.entries().eq(e.iter().copied()));
}

// Review Focus 4: the host draws these strings verbatim.
#[test]
fn bad_text_is_rejected() {
    let mut buf = [0u8; 600];
    let n = encode_numerics(1, &[NUMERIC], &mut buf).unwrap();
    let text_at = 4 + 1 + 2 + 1 + 1 + 4 + 1; // first text byte
    let mut bad = buf;
    bad[text_at] = 0xFF; // invalid UTF-8
    assert_eq!(
        decode(MsgType::Numerics, &bad[..n]).unwrap_err(),
        LinkError::BadPayload
    );
    let mut ctl = buf;
    ctl[text_at] = 0x0A; // control character
    assert_eq!(
        decode(MsgType::Numerics, &ctl[..n]).unwrap_err(),
        LinkError::BadPayload
    );
    let mut long = buf;
    long[text_at - 1] = 200; // text_len past the payload
    assert_eq!(
        decode(MsgType::Numerics, &long[..n]).unwrap_err(),
        LinkError::BadPayload
    );
    assert_eq!(
        decode(MsgType::Numerics, &buf[..n + 1]).unwrap_err(), // trailing byte
        LinkError::BadPayload
    );
    assert_eq!(
        decode(MsgType::Numerics, &buf[..n - 1]).unwrap_err(), // truncated
        LinkError::BadPayload
    );
    // A length within the cap that still runs past the end of the payload.
    let mut overrun = buf;
    let unit_len_at = text_at + 2; // after the 2-byte text "72"
    assert_eq!(overrun[unit_len_at], 3);
    overrun[unit_len_at] = 8;
    assert_eq!(
        decode(MsgType::Numerics, &overrun[..n]).unwrap_err(),
        LinkError::BadPayload
    );
    let too_long = [NumericEntry {
        text: "1234567890123",
        ..NUMERIC
    }];
    assert_eq!(
        encode_numerics(1, &too_long, &mut buf),
        Err(LinkError::PayloadTooLarge)
    );
    let ctl_text = [NumericEntry {
        text: "7\t2",
        ..NUMERIC
    }];
    assert_eq!(
        encode_numerics(1, &ctl_text, &mut buf),
        Err(LinkError::BadPayload)
    );
}

#[test]
fn caps_enforced() {
    let mut buf = [0u8; 600];
    let e = AlarmEntry { text: "X", ..ALARM };
    assert_eq!(
        encode_alarm_state(1, 0, 11, &[e; 11], &mut buf),
        Err(LinkError::PayloadTooLarge)
    );
    // total_active may exceed the entries carried.
    assert!(encode_alarm_state(1, 0, 11, &[e; 10], &mut buf).is_ok());
    assert_eq!(
        encode_numerics(1, &[NUMERIC; 17], &mut buf),
        Err(LinkError::PayloadTooLarge)
    );
}

#[test]
fn enum_fields_are_validated() {
    let mut buf = [0u8; 600];
    let bad_prio = AlarmEntry {
        priority: 4,
        ..ALARM
    };
    assert_eq!(
        encode_alarm_state(1, 0, 1, &[bad_prio], &mut buf),
        Err(LinkError::BadPayload)
    );
    let n = encode_alarm_state(1, 0, 1, &[ALARM], &mut buf).unwrap();
    let prio_at = 8 + 2 + 2;
    buf[prio_at] = 0;
    assert_eq!(
        decode(MsgType::AlarmState, &buf[..n]).unwrap_err(),
        LinkError::BadPayload
    );
    let bad_quality = NumericEntry {
        quality: 5,
        ..NUMERIC
    };
    assert_eq!(
        encode_numerics(1, &[bad_quality], &mut buf),
        Err(LinkError::BadPayload)
    );
}

#[test]
fn max_alarm_state_fits_a_frame() {
    let e = AlarmEntry {
        text: "12345678901234567890123456789012",
        ..ALARM
    };
    assert!(encode_alarm_state(1, 0, 10, &[e; 10], &mut [0u8; 600]).unwrap() <= 600);
    let over = AlarmEntry {
        text: "123456789012345678901234567890123",
        ..ALARM
    };
    assert_eq!(
        encode_alarm_state(1, 0, 1, &[over], &mut [0u8; 600]),
        Err(LinkError::PayloadTooLarge)
    );
}

#[test]
fn wave_samples_sign_extend() {
    let mut buf = [0u8; 600];
    let n = encode_wave(
        100,
        286,
        2,
        &[5, 6],
        &[-1, 2, 0x7F_FFFF, -0x80_0000],
        &mut buf,
    )
    .unwrap();
    let Message::Wave(w) = decode(MsgType::Wave, &buf[..n]).unwrap() else {
        panic!()
    };
    assert_eq!(
        (w.first_sample_no, w.lsb_nv, w.channels, w.n),
        (100, 286, 2, 2)
    );
    assert_eq!(
        (w.signal(0), w.signal(1), w.signal(2)),
        (Some(5), Some(6), None)
    );
    assert_eq!(
        (
            w.sample(0, 0),
            w.sample(1, 0),
            w.sample(0, 1),
            w.sample(1, 1)
        ),
        (Some(-1), Some(2), Some(0x7F_FFFF), Some(-0x80_0000))
    );
    assert_eq!(w.sample(2, 0), None);
    assert_eq!(w.sample(0, 2), None);
}

#[test]
fn wave_i16_and_limits() {
    let mut buf = [0u8; 600];
    let n = encode_wave(0, 0, 1, &[8], &[-32768, 32767, 0], &mut buf).unwrap();
    let Message::Wave(w) = decode(MsgType::Wave, &buf[..n]).unwrap() else {
        panic!()
    };
    assert_eq!(
        (w.sample(0, 0), w.sample(0, 1), w.sample(0, 2)),
        (Some(-32768), Some(32767), Some(0))
    );
    // Out of range for the format, ragged sample count, bad format, no channel.
    assert_eq!(
        encode_wave(0, 0, 1, &[8], &[32768], &mut buf),
        Err(LinkError::BadPayload)
    );
    assert_eq!(
        encode_wave(0, 0, 2, &[1, 2], &[1, 2, 3], &mut buf),
        Err(LinkError::BadPayload)
    );
    assert_eq!(
        encode_wave(0, 0, 3, &[1], &[1], &mut buf),
        Err(LinkError::BadPayload)
    );
    assert_eq!(
        encode_wave(0, 0, 1, &[], &[], &mut buf),
        Err(LinkError::BadPayload)
    );
    // 7 ECG leads, 40 ms at 250 Hz, 24-bit: the release-1 block fits.
    assert!(encode_wave(0, 286, 2, &[0, 1, 2, 3, 4, 5, 6], &[0; 70], &mut buf).is_ok());
    // 8 channels x 30 samples x 3 bytes = 720 > 600.
    assert_eq!(
        encode_wave(0, 0, 2, &[0; 8], &[0; 240], &mut buf),
        Err(LinkError::PayloadTooLarge)
    );
}

#[test]
fn tech_status_round_trip() {
    let e = [
        TechEntry {
            code: TECH_LEAD_OFF,
            signal_idx: 1,
            active: 1,
        },
        TechEntry {
            code: TECH_DISPLAY_FAIL,
            signal_idx: 0xFFFF,
            active: 0,
        },
    ];
    let mut buf = [0u8; 600];
    let n = encode_tech_status(&e, &mut buf).unwrap();
    let Message::TechStatus(t) = decode(MsgType::TechStatus, &buf[..n]).unwrap() else {
        panic!()
    };
    assert!(t.entries().eq(e.iter().copied()));
    let unknown = [TechEntry {
        code: 99,
        signal_idx: 0,
        active: 1,
    }];
    assert_eq!(
        encode_tech_status(&unknown, &mut buf),
        Err(LinkError::BadPayload)
    );
}

#[test]
fn settings_round_trip() {
    let e = [
        SettingEntry {
            signal_idx: 7,
            part: 0xFF,
            field: FIELD_HI_MEDIUM,
            value: 1300,
        },
        SettingEntry {
            signal_idx: SETTING_UNIT,
            part: 1,
            field: 0,
            value: 1,
        },
    ];
    let mut buf = [0u8; 600];
    let n = encode_settings_propose(0xABCD, &e, &mut buf).unwrap();
    let Message::SettingsPropose(p) = decode(MsgType::SettingsPropose, &buf[..n]).unwrap() else {
        panic!()
    };
    assert_eq!(p.proposal_id, 0xABCD);
    assert!(p.entries().eq(e.iter().copied()));

    let head = SettingsEchoHead {
        settings_rev: 12,
        staged: STAGED_REJECTED,
        proposal_id: 0xABCD,
        reject_reason: 2,
        page: 0,
        pages: 1,
    };
    let n = encode_settings_echo(&head, &e, &mut buf).unwrap();
    let Message::SettingsEcho(s) = decode(MsgType::SettingsEcho, &buf[..n]).unwrap() else {
        panic!()
    };
    assert_eq!(s.head, head);
    assert!(s.entries().eq(e.iter().copied()));
    assert_eq!(
        encode_settings_propose(1, &[e[0]; 33], &mut buf),
        Err(LinkError::PayloadTooLarge)
    );
    assert!(encode_settings_echo(&head, &[e[0]; 64], &mut buf).is_ok());
    let bad = SettingsEchoHead { staged: 5, ..head };
    assert_eq!(
        encode_settings_echo(&bad, &e, &mut buf),
        Err(LinkError::BadPayload)
    );
}

#[test]
fn fixed_messages_round_trip() {
    let mut buf = [0u8; 600];

    let hello = Hello {
        proto: 1,
        nonce: [7; 16],
        fw_version: 0x0102_0304,
        catalog_digest: [0x5C; 32],
    };
    let n = encode_hello(&hello, &mut buf).unwrap();
    assert_eq!(n, 53);
    assert_eq!(decode(MsgType::Hello, &buf[..n]), Ok(Message::Hello(hello)));

    let ack = HelloAck {
        proto: 1,
        nonce: [8; 16],
        fw_version: 9,
        fw_hash: [0xAB; 32],
        catalog_digest: [0xCD; 32],
    };
    let n = encode_hello_ack(&ack, &mut buf).unwrap();
    assert_eq!(n, 85);
    assert_eq!(
        decode(MsgType::HelloAck, &buf[..n]),
        Ok(Message::HelloAck(ack))
    );

    let fin = HelloFin {
        catalog_digest: [0xEF; 32],
    };
    let n = encode_hello_fin(&fin, &mut buf).unwrap();
    assert_eq!(
        decode(MsgType::HelloFin, &buf[..n]),
        Ok(Message::HelloFin(fin))
    );

    let n = encode_nak(NAK_NO_SESSION, &mut buf).unwrap();
    assert_eq!(
        decode(MsgType::Nak, &buf[..n]),
        Ok(Message::Nak(Nak {
            reason: NAK_NO_SESSION
        }))
    );
    assert_eq!(
        decode(MsgType::Nak, &[9]).unwrap_err(),
        LinkError::BadPayload
    );

    let hb = Heartbeat {
        rendered_alarm_seq: 42,
        alarms_shown: 2,
        rendered_block_seq: 77,
        shown_mask: 0b1011,
        token: 0xDEAD_BEEF,
        frame_counter: 1000,
    };
    let n = encode_heartbeat(&hb, &mut buf).unwrap();
    assert_eq!(n, 19);
    assert_eq!(
        decode(MsgType::Heartbeat, &buf[..n]),
        Ok(Message::Heartbeat(hb))
    );
    // Fixed-size payloads must match exactly.
    assert_eq!(
        decode(MsgType::Heartbeat, &buf[..n + 1]).unwrap_err(),
        LinkError::BadPayload
    );
    assert_eq!(
        decode(MsgType::Heartbeat, &buf[..n - 1]).unwrap_err(),
        LinkError::BadPayload
    );

    let ai = AiAdvisory {
        advisory_id: 5,
        model_id: 2,
        model_ver: 0x0001_0002,
        score_x1000: 873,
        inputs_hash: [0x11; 32],
    };
    let n = encode_ai_advisory(&ai, &mut buf).unwrap();
    assert_eq!(
        decode(MsgType::AiAdvisory, &buf[..n]),
        Ok(Message::AiAdvisory(ai))
    );

    let n = encode_time_sync(1_800_000_000_000, &mut buf).unwrap();
    assert_eq!(
        decode(MsgType::TimeSync, &buf[..n]),
        Ok(Message::TimeSync(TimeSync {
            unix_ms: 1_800_000_000_000
        }))
    );
}

#[test]
fn empty_and_small_buffers() {
    assert_eq!(
        encode_numerics(1, &[NUMERIC], &mut [0u8; 8]),
        Err(LinkError::BufferTooSmall)
    );
    let mut buf = [0u8; 600];
    let n = encode_numerics(3, &[], &mut buf).unwrap();
    let Message::Numerics(m) = decode(MsgType::Numerics, &buf[..n]).unwrap() else {
        panic!()
    };
    assert_eq!(m.entries().count(), 0);
    for t in [
        0x01u8, 0x02, 0x03, 0x04, 0x10, 0x11, 0x12, 0x13, 0x14, 0x20, 0x21, 0x22, 0x23,
    ] {
        assert!(decode(MsgType::from_u8(t).unwrap(), &[]).is_err(), "{t:#x}");
    }
}

// Alarm core (2026-11-17): two more technical codes.
#[test]
fn stale_and_settings_storage_codes_are_valid() {
    let e = [
        TechEntry {
            code: TECH_STALE_SIGNAL,
            signal_idx: 7,
            active: 1,
        },
        TechEntry {
            code: TECH_SETTINGS_STORAGE,
            signal_idx: SIGNAL_NONE,
            active: 1,
        },
    ];
    assert_eq!((TECH_STALE_SIGNAL, TECH_SETTINGS_STORAGE), (12, 13));
    let mut buf = [0u8; 600];
    let n = encode_tech_status(&e, &mut buf).unwrap();
    let Message::TechStatus(t) = decode(MsgType::TechStatus, &buf[..n]).unwrap() else {
        panic!()
    };
    assert!(t.entries().eq(e.iter().copied()));
    let unknown = [TechEntry {
        code: 14,
        signal_idx: 0,
        active: 1,
    }];
    assert_eq!(
        encode_tech_status(&unknown, &mut buf),
        Err(LinkError::BadPayload)
    );
    assert_eq!(
        (
            REJECT_OUT_OF_BOUNDS,
            REJECT_NOT_ADJUSTABLE,
            REJECT_UNKNOWN,
            REJECT_PENDING,
            REJECT_MALFORMED
        ),
        (1, 2, 3, 4, 5)
    );
}
