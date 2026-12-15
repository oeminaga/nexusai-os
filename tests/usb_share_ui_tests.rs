//! Host tests for `src/kernel/usb_share_ui.rs` (2026-11-16, USB MTP board
//! transport plan 3 Task 6): the on-screen sign-in window's form rules and
//! the texts it shows.  The window itself (`assets/usb/usb_share.nxui`) is
//! validated by `tests/nxui_tests.rs::usb_share_doc_parses`.  A wrong text
//! here is a clinician told the PC is not being served when it is, or a
//! plain export shown without its warning.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/usb_share_ui.rs"]
mod usb_share_ui;

use usb_share_ui::*;

#[test]
fn form_rules() {
    assert_eq!(check_form("nurse1", "pw", "123456"), Ok(()));
    assert_eq!(check_form("", "pw", "123456"), Err("Enter your username."));
    assert_eq!(
        check_form("nurse1", "", "123456"),
        Err("Enter your password.")
    );
    let code_msg = Err("The code is the 6 digits from your authenticator.");
    for bad in [
        "",
        "12345",
        "12345a",
        "1234567",
        "-12345",
        "12 345",
        "１２３４５６",
    ] {
        assert_eq!(check_form("nurse1", "pw", bad), code_msg, "code {bad:?}");
    }
    // 32 characters is the user_store name cap; 33 is refused here before
    // any PBKDF2 work.
    let u32c = "a".repeat(32);
    let u33c = "a".repeat(33);
    assert_eq!(check_form(&u32c, "pw", "000000"), Ok(()));
    assert_eq!(
        check_form(&u33c, "pw", "000000"),
        Err("Enter your username.")
    );
    // The first failing field wins, in form order.
    assert_eq!(check_form("", "", "x"), Err("Enter your username."));
    assert_eq!(check_form("n", "", "x"), Err("Enter your password."));
}

#[test]
fn status_texts_no_session_session_plain() {
    let none = StatusView {
        user: None,
        files: 0,
        bytes: 0,
        plain: false,
        preparing: None,
    };
    assert_eq!(
        status_texts(&none),
        (
            "Sign in to share the export folder with the PC.".to_string(),
            String::new(),
            String::new()
        )
    );
    let live = StatusView {
        user: Some("nurse1".to_string()),
        files: 3,
        bytes: 5 * 1_048_576 + 524_288,
        plain: false,
        preparing: None,
    };
    assert_eq!(
        status_texts(&live),
        (
            "Sharing with the PC as nurse1.".to_string(),
            "3 files, 5.5 MB sent".to_string(),
            String::new()
        )
    );
    // MB = bytes / 1 048 576, one decimal, never rounded up past what left.
    let zero = StatusView {
        user: Some("a".to_string()),
        files: 0,
        bytes: 0,
        plain: false,
        preparing: None,
    };
    assert_eq!(status_texts(&zero).1, "0 files, 0.0 MB sent");
    let almost = StatusView {
        bytes: 1_048_575,
        ..zero.clone()
    };
    assert_eq!(status_texts(&almost).1, "0 files, 0.9 MB sent");
    let huge = StatusView {
        bytes: u64::MAX,
        ..zero.clone()
    };
    assert!(status_texts(&huge).1.ends_with(" MB sent"));
    // Plain mode: the badge, with and without a session.
    let plain_none = StatusView {
        plain: true,
        ..none.clone()
    };
    let badge = "PLAIN EXPORT - files leave this device unencrypted";
    assert_eq!(status_texts(&plain_none).2, badge);
    let plain_live = StatusView {
        plain: true,
        ..live.clone()
    };
    let (s, c, b) = status_texts(&plain_live);
    assert_eq!(s, "Sharing with the PC as nurse1.");
    assert_eq!(c, "3 files, 5.5 MB sent");
    assert_eq!(b, badge);
    // Every text fits an NXUI label (64 bytes) even with a 32-char user.
    let long = StatusView {
        user: Some("u".repeat(32)),
        files: u64::MAX,
        bytes: u64::MAX,
        plain: true,
        preparing: None,
    };
    let (s, c, b) = status_texts(&long);
    assert!(
        s.len() <= 64 && c.len() <= 64 && b.len() <= 64,
        "{s:?} {c:?} {b:?}"
    );
}

#[test]
fn passphrase_text_exact() {
    assert_eq!(
        passphrase_text("abcde-fghjk-mnpqr-stvwx-yz012-34567"),
        "Passphrase for the .zip files: abcde-fghjk-mnpqr-stvwx-yz012-34567"
    );
}

#[test]
fn refusal_text_drops_the_console_prefix() {
    assert_eq!(refusal_text("user: bad credentials"), "Bad credentials");
    assert_eq!(
        refusal_text("usb: sharing is disabled"),
        "Sharing is disabled"
    );
    assert_eq!(refusal_text("Already plain"), "Already plain");
    assert_eq!(refusal_text(""), "");
}

#[test]
fn percent_is_floored_and_clamped() {
    assert_eq!(percent(0, 0), 0);
    assert_eq!(percent(5, 0), 0);
    assert_eq!(percent(0, 100), 0);
    assert_eq!(percent(1, 3), 33);
    assert_eq!(percent(99, 100), 99);
    // Never 100 before the last byte: the window flips to "sharing" at the
    // moment the volume is presented, not before.
    assert_eq!(percent(999, 1000), 99);
    assert_eq!(percent(100, 100), 100);
    assert_eq!(percent(200, 100), 100);
    assert_eq!(percent(u64::MAX, u64::MAX), 100);
    assert_eq!(percent(u64::MAX - 1, u64::MAX), 99);
}

#[test]
fn preparing_state_shows_percentage() {
    let live = StatusView {
        user: Some("nurse1".to_string()),
        files: 0,
        bytes: 0,
        plain: false,
        preparing: Some(42),
    };
    let (s, c, b) = status_texts(&live);
    assert_eq!(s, "Preparing files 42%");
    assert_eq!(c, "");
    assert_eq!(b, "");
    // Plain badge still rides along; no session = no preparing text.
    let plain = StatusView {
        plain: true,
        ..live.clone()
    };
    assert!(!status_texts(&plain).2.is_empty());
    let none = StatusView { user: None, ..live };
    assert!(status_texts(&none).0.starts_with("Sign in"));
}

#[test]
fn window_state_note_kinds() {
    let mut v = StatusView {
        user: None,
        files: 0,
        bytes: 0,
        plain: false,
        preparing: None,
    };
    assert_eq!(window_state(&v), "signed out");
    v.user = Some(String::from("nurse1"));
    v.preparing = Some(0);
    assert_eq!(window_state(&v), "preparing");
    v.preparing = None;
    assert_eq!(window_state(&v), "sharing");
}
