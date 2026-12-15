//! Frame codec + CRC-32C tests (safety-link plan Task 1).

use nxsafe_link::{crc::crc32c, frame::*, LinkError};

fn hdr() -> Header {
    Header {
        msg_type: 0x11,
        src: ADDR_MCU,
        dst: ADDR_HOST,
        tx_session: 0x1122_3344,
        rx_session: 0x5566_7788,
        seq: 7,
        mcu_time_ms: 0x0102_0304_0506_0708,
    }
}

#[test]
fn crc32c_check_value() {
    assert_eq!(crc32c(&[b"123456789"]), 0xE306_9283);
}

#[test]
fn crc32c_parts_equal_whole() {
    assert_eq!(crc32c(&[b"1234", b"56789"]), 0xE306_9283);
}

#[test]
fn round_trip() {
    let mut buf = [0u8; MAX_FRAME];
    let n = encode(&hdr(), b"abc", &[0xAA; TAG_LEN], &mut buf).unwrap();
    assert_eq!(n, 28 + 3 + 16 + 4);
    assert_eq!(&buf[..8], &[0x4E, 0x58, 1, 0x11, 1, 2, 3, 0]);
    let f = decode(&buf[..n]).unwrap();
    assert_eq!(f.header, hdr());
    assert_eq!(f.payload, b"abc");
    assert_eq!(f.tag, [0xAA; TAG_LEN]);
    assert_eq!(f.signed, &buf[..31]);
}

// Review Focus 3: truncated and corrupted frames are errors, never panics.
#[test]
fn every_prefix_and_bit_flip_is_rejected() {
    let mut buf = [0u8; MAX_FRAME];
    let n = encode(&hdr(), &[0x5A; 40], &[0; TAG_LEN], &mut buf).unwrap();
    for len in 0..n {
        assert!(decode(&buf[..len]).is_err(), "prefix {len}");
    }
    for bit in 0..n * 8 {
        let mut b = buf;
        b[bit / 8] ^= 1 << (bit % 8);
        assert!(decode(&b[..n]).is_err(), "bit {bit}");
    }
}

#[test]
fn limits() {
    let mut buf = [0u8; MAX_FRAME + 1];
    assert_eq!(
        encode(&hdr(), &[0; MAX_PAYLOAD + 1], &[0; TAG_LEN], &mut buf),
        Err(LinkError::PayloadTooLarge)
    );
    assert_eq!(
        encode(&hdr(), b"abc", &[0; TAG_LEN], &mut buf[..10]),
        Err(LinkError::BufferTooSmall)
    );
    assert_eq!(
        encode(&hdr(), &[0; MAX_PAYLOAD], &[0; TAG_LEN], &mut buf).unwrap(),
        MAX_FRAME
    );
    assert_eq!(
        decode(&[0u8; MAX_FRAME + 1]).unwrap_err(),
        LinkError::TooLong
    );
    assert_eq!(decode(&[0u8; 47]).unwrap_err(), LinkError::TooShort);
}

// A frame whose length field disagrees with its real length (CRC made valid).
#[test]
fn lying_payload_len_is_bad_length() {
    let mut buf = [0u8; MAX_FRAME];
    let n = encode(&hdr(), b"abcd", &[0; TAG_LEN], &mut buf).unwrap();
    buf[6] = 3;
    let c = crc32c(&[&buf[..n - 4]]).to_le_bytes();
    buf[n - 4..n].copy_from_slice(&c);
    assert_eq!(decode(&buf[..n]).unwrap_err(), LinkError::BadLength);
}
