//! Host tests for `src/kernel/usb_export_rules.rs` (2026-11-16, USB MTP
//! recording export plan 2 Task 3): the persisted site settings (sharing on
//! / off, encrypted vs plain), the export manifest, who may export, the
//! session passphrase and the automatic-logoff timing.  A wrong answer here
//! is PHI leaving the device unencrypted or to the wrong person.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/usb_export_rules.rs"]
mod usb_export_rules;

use usb_export_rules::*;

const KEY: [u8; 32] = [0x33; 32];

#[test]
fn settings_default_is_disabled_encrypted() {
    let d = Settings::default();
    assert!(!d.enabled);
    assert_eq!(d.mode, ExportMode::Encrypted);
}

#[test]
fn settings_roundtrip() {
    for s in [
        Settings {
            enabled: true,
            mode: ExportMode::Plain,
            ..Settings::default()
        },
        Settings {
            enabled: false,
            mode: ExportMode::Encrypted,
            ..Settings::default()
        },
    ] {
        assert_eq!(decode_settings(&encode_settings(&s, &KEY), &KEY), Some(s));
    }
}

#[test]
fn settings_tampered_rejected() {
    let b = encode_settings(
        &Settings {
            enabled: true,
            mode: ExportMode::Encrypted,
            ..Settings::default()
        },
        &KEY,
    );
    for i in 0..b.len() {
        let mut t = b.clone();
        t[i] ^= 0x01;
        assert_eq!(decode_settings(&t, &KEY), None, "bit flip at {i} accepted");
    }
    assert_eq!(decode_settings(&b[..b.len() - 1], &KEY), None);
}

#[test]
fn settings_wrong_key_rejected() {
    let b = encode_settings(&Settings::default(), &KEY);
    assert_eq!(decode_settings(&b, &[0x44; 32]), None);
}

fn entry(name: &str, n: u8) -> ExportEntry {
    ExportEntry {
        name: name.into(),
        size: 1000 + u64::from(n),
        sha256: [n; 32],
        exported_unix: 1_763_000_000 + u64::from(n),
        by: u32::from(n),
    }
}

#[test]
fn manifest_roundtrip() {
    let es = vec![entry("scan1", 1), entry("ultra-2.dat", 2)];
    assert_eq!(decode_manifest(&encode_manifest(&es, &KEY), &KEY), Ok(es));
    assert_eq!(
        decode_manifest(&encode_manifest(&[], &KEY), &KEY),
        Ok(vec![])
    );
}

#[test]
fn manifest_tampered_rejected() {
    let mut b = encode_manifest(&[entry("scan1", 1)], &KEY);
    let mid = b.len() / 2;
    b[mid] ^= 0x80;
    assert_eq!(decode_manifest(&b, &KEY), Err(ManifestError::Digest));
    let b = encode_manifest(&[entry("scan1", 1)], &KEY);
    assert_eq!(decode_manifest(&b, &[0; 32]), Err(ManifestError::Digest));
    for n in 0..b.len() {
        assert!(
            decode_manifest(&b[..n], &KEY).is_err(),
            "prefix {n} decoded"
        );
    }
}

/// The encoder does not police content (the service does, before it
/// writes); a validly sealed file that breaks a rule must still be refused:
/// the digest proves integrity, not that the content follows the rules.
fn sealed(entries: &[ExportEntry]) -> Vec<u8> {
    encode_manifest(entries, &KEY)
}

#[test]
fn manifest_duplicate_name_rejected() {
    let b = sealed(&[entry("scan1", 1), entry("scan1", 2)]);
    assert_eq!(decode_manifest(&b, &KEY), Err(ManifestError::Duplicate));
}

#[test]
fn manifest_too_many_rejected() {
    let many: Vec<ExportEntry> = (0..=MAX_EXPORTS)
        .map(|i| entry(&format!("r{i}"), (i % 250) as u8))
        .collect();
    assert_eq!(
        decode_manifest(&sealed(&many), &KEY),
        Err(ManifestError::TooMany)
    );
}

#[test]
fn manifest_bad_name_rejected() {
    for bad in ["../x", ".hidden", "", "a/b", "sp ace", "é"] {
        let b = sealed(&[entry(bad, 1)]);
        assert_eq!(
            decode_manifest(&b, &KEY),
            Err(ManifestError::BadName),
            "{bad:?}"
        );
    }
}

#[test]
fn export_name_rule() {
    assert!(valid_export_name("scan1"));
    assert!(valid_export_name("Ultra_2.dat"));
    assert!(valid_export_name(&"a".repeat(64)));
    assert!(!valid_export_name(&"a".repeat(65)));
    assert!(!valid_export_name(".x"));
    assert!(!valid_export_name("a..b/.."));
}

#[test]
fn export_allowed_admin_and_clinician_only() {
    assert!(export_allowed(0)); // admin
    assert!(export_allowed(1)); // clinician
    for r in [2u8, 3, 4, 9] {
        // patient (holds ExportPatientData, still refused), auditor,
        // researcher, unknown
        assert!(!export_allowed(r), "role {r}");
    }
}

#[test]
fn passphrase_shape() {
    assert_eq!(
        passphrase_from(&[0; 30]),
        "00000-00000-00000-00000-00000-00000"
    );
    assert_eq!(
        passphrase_from(&[31; 30]),
        "zzzzz-zzzzz-zzzzz-zzzzz-zzzzz-zzzzz"
    );
    // Only the low 5 bits count: 32 divides 256, so no modulo bias.
    assert_eq!(passphrase_from(&[32; 30]), passphrase_from(&[0; 30]));
    let mut r = [0u8; 30];
    for (i, b) in r.iter_mut().enumerate() {
        *b = i as u8;
    }
    let p = passphrase_from(&r);
    assert_eq!(p.len(), 35);
    let symbols: String = p.chars().filter(|c| *c != '-').collect();
    assert_eq!(symbols.as_bytes(), &PASSPHRASE_ALPHABET[..30]);
    // No ambiguous letters a person could mistype.
    for c in ['i', 'l', 'o', 'u'] {
        assert!(!PASSPHRASE_ALPHABET.contains(&(c as u8)));
    }
}

#[test]
fn expiry_boundaries() {
    assert_eq!(expiry(1000, 1000, 1599), None);
    assert_eq!(expiry(1000, 1000, 1600), Some(EndReason::Idle));
    assert_eq!(expiry(1000, 4599, 4599), None);
    assert_eq!(expiry(1000, 4599, 4600), Some(EndReason::MaxDuration));
    // Maximum duration wins even when the session was active a second ago.
    assert_eq!(expiry(1000, 5000, 5001), Some(EndReason::MaxDuration));
    // A clock that went backwards never expires anything.
    assert_eq!(expiry(1000, 1000, 10), None);
}

#[test]
fn prepare_cap_boundary() {
    assert!(!prepare_expired(1000, 2799));
    assert!(prepare_expired(1000, 2800));
    // A clock behind the start never expires anything.
    assert!(!prepare_expired(1000, 10));
}

#[test]
fn scope_and_transport_labels() {
    assert_eq!(Scope::Released.label(), "released");
    assert_eq!(Scope::Home.label(), "home");
    assert_eq!(Transport::Msc.label(), "msc");
    assert_eq!(Transport::Mtp.label(), "mtp");
}

#[test]
fn end_reason_labels() {
    let all = [
        (EndReason::Stopped, "stopped"),
        (EndReason::Idle, "idle"),
        (EndReason::MaxDuration, "max_duration"),
        (EndReason::Unplugged, "unplugged"),
        (EndReason::UserRemoved, "user_removed"),
        (EndReason::CredentialsReset, "credentials_reset"),
        (EndReason::Disabled, "disabled"),
        (EndReason::PrepareTimeout, "prepare_timeout"),
        (EndReason::Ejected, "ejected"),
    ];
    for (r, l) in all {
        assert_eq!(r.label(), l);
    }
}

#[test]
fn tally_first_read_once_per_handle() {
    let mut t = ReadTally::new();
    assert!(t.first_read(3));
    assert!(!t.first_read(3));
    assert!(t.first_read(4));
    t.add_bytes(100);
    t.add_bytes(23);
    assert_eq!((t.files(), t.bytes()), (2, 123));
}

/// Review 2026-11-16 I-1: a handle is bound to one export (name + sha256 +
/// export time).  Unexport + re-export of the same name must never resolve
/// the old handle to the new file — that would serve new bytes with no
/// object_read row and under the old object's CTR keystream.
#[test]
fn reexport_gets_a_new_handle_and_old_handle_dies() {
    let mut t = HandleTable::new();
    let v1 = vec![entry("scan1", 1)];
    assert_eq!(t.refresh(&v1), Vec::<u32>::new());
    assert_eq!(t.handles(), vec![1]);
    assert_eq!(t.lookup(1, &v1), Some(0));
    // Re-exported (new content, new time) — even BEFORE the PC re-lists,
    // the old handle no longer resolves.
    let mut e2 = entry("scan1", 2);
    e2.name = "scan1".into();
    let v2 = vec![e2];
    assert_eq!(t.lookup(1, &v2), None);
    assert_eq!(t.refresh(&v2), vec![1], "old handle reported dropped");
    assert_eq!(t.handles(), vec![2]);
    assert_eq!(t.lookup(2, &v2), Some(0));
    assert_eq!(t.lookup(1, &v2), None);
}

#[test]
fn handles_stable_and_never_reused() {
    let mut t = HandleTable::new();
    let v = vec![entry("a", 1), entry("b", 2)];
    t.refresh(&v);
    assert_eq!(t.handles(), vec![1, 2]);
    t.refresh(&v);
    assert_eq!(t.handles(), vec![1, 2]);
    let only_b = vec![entry("b", 2)];
    assert_eq!(t.refresh(&only_b), vec![1]);
    assert_eq!(t.lookup(2, &only_b), Some(0));
    let back = vec![entry("b", 2), entry("a", 1)];
    t.refresh(&back);
    assert_eq!(t.handles(), vec![2, 3], "a came back under a fresh handle");
}

/// Review 2026-11-16 I-3: the spec signs in "on the device" — sharing,
/// the site settings and export staging are local-console only; agents
/// never.
#[test]
fn device_verbs_local_console_only() {
    assert!(device_verb_allowed(true, false));
    assert!(!device_verb_allowed(false, false)); // SSH
    assert!(!device_verb_allowed(true, true)); // agent on the console state
    assert!(!device_verb_allowed(false, true));
}

fn v1_record(enabled: u8, mode: u8) -> Vec<u8> {
    // Hand-built v1 record, exactly what boards already hold.
    let mut b = Vec::new();
    b.extend_from_slice(SETTINGS_MAGIC);
    b.push(enabled);
    b.push(mode);
    let mut m = <hmac::Hmac<sha2::Sha256> as hmac::Mac>::new_from_slice(&KEY).unwrap();
    hmac::Mac::update(&mut m, &b);
    b.extend_from_slice(&hmac::Mac::finalize(m).into_bytes());
    b
}

#[test]
fn v1_settings_decode_as_released_msc() {
    let s = decode_settings(&v1_record(1, 1), &KEY).unwrap();
    assert_eq!(
        s,
        Settings {
            enabled: true,
            mode: ExportMode::Plain,
            scope: Scope::Released,
            transport: Transport::Msc
        }
    );
}

#[test]
fn v2_settings_round_trip() {
    let s = Settings {
        enabled: true,
        mode: ExportMode::Plain,
        scope: Scope::Home,
        transport: Transport::Mtp,
    };
    let b = encode_settings(&s, &KEY);
    assert_eq!(&b[..8], SETTINGS_MAGIC_V2);
    assert_eq!(decode_settings(&b, &KEY), Some(s));
}

#[test]
fn home_roots_are_boundary_checked() {
    assert!(home_path_allowed("/rec"));
    assert!(home_path_allowed("/rec/a"));
    assert!(home_path_allowed("/var/medical/x"));
    assert!(!home_path_allowed("/recx"));
    assert!(!home_path_allowed("/etc/shadow"));
    assert!(!home_path_allowed("/var/log/x"));
    assert!(!home_path_allowed(""));
}

#[test]
fn home_scope_needs_plain_mode() {
    assert!(scope_allowed(Scope::Home, ExportMode::Plain));
    assert!(!scope_allowed(Scope::Home, ExportMode::Encrypted));
    assert!(scope_allowed(Scope::Released, ExportMode::Encrypted));
    assert!(scope_allowed(Scope::Released, ExportMode::Plain));
}

#[test]
fn clinician_session_is_always_released() {
    assert_eq!(session_scope(Scope::Home, false), Scope::Released);
    assert_eq!(session_scope(Scope::Home, true), Scope::Home);
    assert_eq!(session_scope(Scope::Released, true), Scope::Released);
}

#[test]
fn plain_export_allows_over_4gib() {
    assert!(export_file_allowed(ExportMode::Plain, "a.wav", false));
    assert!(!export_file_allowed(ExportMode::Encrypted, "a.wav", false));
    assert!(export_file_allowed(ExportMode::Encrypted, "a.wav", true));
    assert!(!export_file_allowed(ExportMode::Plain, ".hidden", true));
}

#[test]
fn the_event_log_gets_the_kind_of_a_file_and_never_its_name() {
    assert_eq!(file_kind("/rec/tanaka_miller.WAV"), "wav");
    assert_eq!(file_kind("tanaka.txt"), "txt");
    // A made-up extension is a piece of the name.
    assert_eq!(file_kind("scan.tanaka"), "other");
    assert_eq!(file_kind("/var/tanaka.d/scan"), "none");
    assert_eq!(file_kind(""), "none");
    assert_eq!(
        file_event_detail("/rec/tanaka.wav", Some(17), "via:msc"),
        "kind:wav/size:17/via:msc"
    );
    assert_eq!(file_event_detail("tanaka", None, ""), "kind:none");
    for name in [
        "/rec/tanaka",
        "tanaka.wav",
        "x.tanaka",
        ".tanaka",
        "a.b.tanaka",
    ] {
        let d = file_event_detail(name, Some(u64::MAX), "err:not-found");
        assert!(!d.contains("tanaka"), "{d}");
    }
    // The log cuts a field at 64 bytes.
    let d = file_event_detail(
        "a.mjpeg",
        Some(9_999_999_999),
        "via:msc/read-by:host/encrypted",
    );
    assert!(d.len() <= 64, "{d}");
}

/// The glue is not built for the host: its text is checked.  `chain_text` may
/// name the file (it goes into the chained row's checksum alone).
#[test]
fn no_event_of_the_export_gets_a_file_name() {
    let src = include_str!("../src/kernel/usb_export.rs");
    let body = src
        .split("fn file_event(")
        .nth(1)
        .and_then(|s| s.split("\n}\n").next())
        .expect("file_event");
    let log = body.split("log_line(").nth(1).expect("the log line");
    assert!(!log.contains("chain_text"), "{log}");
    assert!(!src.contains("audit_path_field"));
    for (action, at_least) in [
        ("\"export\"", 1),
        ("\"unexport\"", 1),
        ("\"object_read\"", 2),
    ] {
        let n = src
            .split("file_event(")
            .skip(2)
            .filter(|call| call.split(");").next().is_some_and(|c| c.contains(action)))
            .count();
        assert!(n >= at_least, "{action}: {n}");
    }
}

#[test]
fn home_path_rejects_traversal_and_malformed() {
    for p in [
        "/rec/../etc/shadow",
        "/rec/../var/log/x",
        "/rec/",
        "/rec//x",
        "/REC/a",
        "/rec/./a",
        "rec/a",
        "/",
    ] {
        assert!(!home_path_allowed(p), "{p} accepted");
    }
    for p in ["/rec", "/rec/a", "/var/medical/x/y.json"] {
        assert!(home_path_allowed(p), "{p} refused");
    }
}

#[test]
fn session_expiry_pauses_idle_while_preparing() {
    // MTP-only / plain session (timers from sign-in, never preparing).
    assert_eq!(session_expiry(0, 0, 599, None, true), None);
    assert_eq!(session_expiry(0, 0, 600, None, true), Some(EndReason::Idle));
    // First preparation: no timers yet, only the cap runs.
    assert_eq!(session_expiry(0, 0, 1799, Some(0), false), None);
    assert_eq!(
        session_expiry(0, 0, 1800, Some(0), false),
        Some(EndReason::PrepareTimeout)
    );
    // Mid-session re-preparation: the idle timer is paused (a PC polling
    // TEST UNIT READY on BECOMING READY is not idle), the total cap is not.
    assert_eq!(
        session_expiry(0, 100, 100 + IDLE_S + 5, Some(700), true),
        None
    );
    assert_eq!(
        session_expiry(0, 0, MAX_S, Some(MAX_S - 10), true),
        Some(EndReason::MaxDuration)
    );
    // Timers stopped and not preparing (cannot happen; never expires).
    assert_eq!(session_expiry(0, 0, MAX_S, None, false), None);
}

#[test]
fn prepare_cap_survives_re_presentation() {
    // Entering Preparing from Ready starts the cap now; a re-presentation
    // while still Preparing keeps the original start.
    assert_eq!(prepare_started(None, 500), 500);
    assert_eq!(prepare_started(Some(100), 500), 100);
}

#[test]
fn shown_transport_is_the_running_function() {
    assert_eq!(shown_transport(None, Transport::Msc), Transport::Msc);
    assert_eq!(shown_transport(None, Transport::Mtp), Transport::Mtp);
    assert_eq!(
        shown_transport(Some(Transport::Mtp), Transport::Msc),
        Transport::Mtp
    );
    assert_eq!(
        shown_transport(Some(Transport::Msc), Transport::Mtp),
        Transport::Msc
    );
}
