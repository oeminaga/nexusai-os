//! Host tests for access tokens from a hospital's SMART authorization server
//! (2026-12-23).  Mounts the REAL leaves; nothing here is a replica.
//!
//! IEC 62304 §5.5 unit verification for the FHIR access decision.

#![allow(dead_code)]

extern crate alloc;

#[path = "../src/kernel/pqc_sig.rs"]
mod pqc_sig;
#[path = "../src/kernel/smart_json.rs"]
mod smart_json;
#[path = "../src/kernel/smart_rs.rs"]
mod smart_rs;
#[path = "../src/kernel/smart_sig.rs"]
mod smart_sig;

#[path = "../src/kernel/console_line.rs"]
mod console_line;
#[path = "../src/kernel/req_buf.rs"]
mod req_buf;

// What a FHIR request needs: the real parser, with the modules it reaches.
#[path = "../src/kernel/fhir_uscore.rs"]
mod fhir_uscore;
#[path = "../src/kernel/hl7_msg.rs"]
mod hl7_msg;
#[path = "../src/kernel/hl7_store.rs"]
mod hl7_store;
#[path = "../src/kernel/hl7.rs"]
mod kernel_hl7;
#[path = "../src/kernel/json_lite.rs"]
mod kernel_json_lite;
#[path = "../src/kernel/time_civil.rs"]
mod kernel_time_civil;
mod kernel {
    /// Only the HL7 builders in the mounted files' own tests read it.
    pub mod wallclock {
        pub fn now_unix_secs() -> Option<u64> {
            Some(1_798_041_600)
        }
    }
    pub mod json_lite {
        pub use crate::kernel_json_lite::*;
    }
    pub mod time_civil {
        pub use crate::kernel_time_civil::*;
    }
}

#[path = "../src/kernel/fs_write_policy.rs"]
mod fs_write_policy;

mod json {
    use super::smart_json::{parse, Value};

    fn ok(s: &str) -> Value {
        parse(s.as_bytes()).unwrap_or_else(|_| panic!("refused: {s}"))
    }
    fn refused(s: &[u8]) -> bool {
        parse(s).is_err()
    }

    /// `json_lite` keeps numbers as `f32`, which rounds this to a multiple
    /// of 128 seconds: the reason this reader exists.
    #[test]
    fn smart_json_keeps_unix_seconds_exact() {
        assert_eq!(
            ok(r#"{"exp":1798041601}"#).get("exp").unwrap().as_int(),
            Some(1_798_041_601)
        );
        assert_eq!(ok("9007199254740993").as_int(), Some(9_007_199_254_740_993));
        assert_eq!(ok("-7").as_int(), Some(-7));
        assert_eq!(ok("-9223372036854775808").as_int(), Some(i64::MIN));
        assert_eq!(ok("0").as_int(), Some(0));
    }

    #[test]
    fn smart_json_fraction_is_other() {
        for s in ["1.5", "1e3", "1.0", "99999999999999999999", "-0.5E-2"] {
            assert_eq!(ok(s), Value::Other, "{s}");
            assert_eq!(ok(s).as_int(), None);
        }
    }

    #[test]
    fn smart_json_reads_every_kind() {
        let v = ok(" {\"a\" : [null, true, false, \"x\\u00e9\\ud83d\\ude00\\n\"], \"b\":{}} ");
        assert_eq!(
            v.get("a").unwrap().as_arr().unwrap(),
            &[
                Value::Null,
                Value::Bool(true),
                Value::Bool(false),
                Value::Str("x\u{e9}\u{1f600}\n".into())
            ]
        );
        assert!(v.get("b").unwrap().as_obj().unwrap().is_empty());
        assert!(v.get("c").is_none());
        assert_eq!(ok("\"é\"").as_str(), Some("é"));
    }

    #[test]
    fn smart_json_refuses_repeated_key() {
        for s in [
            r#"{"a":1,"a":2}"#,
            r#"{"x":[{"a":1,"b":2,"a":1}]}"#,
            r#"{"a":1,"\u0061":2}"#,
        ] {
            assert!(refused(s.as_bytes()), "{s}");
        }
        // The same name in two different objects is fine.
        ok(r#"{"a":{"a":1},"b":{"a":1}}"#);
    }

    #[test]
    fn smart_json_refuses() {
        let list: &[&[u8]] = &[
            b"",
            b"  ",
            b"{} x",
            b"{}{}",
            b"01",
            b"-",
            b"1.",
            b"1e",
            b"+1",
            b".5",
            b"NaN",
            b"tru",
            b"\"a\nb\"",
            b"\"a",
            b"\"\\x\"",
            br#""\ud800""#,
            br#""\ud800\u0041""#,
            br#""\udc00""#,
            br#""\u+123""#,
            b"\"\xff\"",
            b"\"\xc3\"",
            b"[1,]",
            b"[1 2]",
            b"[",
            b"{\"a\":1,}",
            b"{\"a\"}",
            b"{a:1}",
            b"\xef\xbb\xbf{}",
        ];
        for s in list {
            assert!(refused(s), "{:?}", String::from_utf8_lossy(s));
        }
    }

    #[test]
    fn smart_json_depth_limit() {
        ok(&format!("{}{}", "[".repeat(8), "]".repeat(8)));
        assert!(refused(
            format!("{}{}", "[".repeat(9), "]".repeat(9)).as_bytes()
        ));
        assert!(refused("[".repeat(100_000).as_bytes()));
    }
}

/// Settings file text for the tests: the design's example with real key bytes.
mod sample {
    pub const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

    /// base64url without padding (the encoder half, for tests only).
    pub fn b64(data: &[u8]) -> String {
        let mut out = String::new();
        for c in data.chunks(3) {
            let n = (u32::from(c[0]) << 16)
                | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
                | u32::from(*c.get(2).unwrap_or(&0));
            for i in 0..=c.len() {
                out.push(B64[(n >> (18 - 6 * i)) as usize & 63] as char);
            }
        }
        out
    }

    pub const CERT_A: [u8; 32] = [0xA1; 32];
    pub const CERT_A2: [u8; 32] = [0xA2; 32];
    pub const CERT_B: [u8; 32] = [0xB1; 32];
    pub const STRANGER: [u8; 32] = [0xEE; 32];

    pub fn hex(d: &[u8]) -> String {
        d.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// A modulus of `bits` bits (odd, top bit set); not a real key.
    pub fn modulus(bits: usize) -> Vec<u8> {
        let mut n = vec![0xFFu8; bits.div_ceil(8)];
        n[0] = 0xFF >> (n.len() * 8 - bits);
        n
    }

    pub fn ec_key(kid: &str) -> String {
        format!(
            r#"{{"kid":"{kid}","alg":"ES384","x":"{}","y":"{}"}}"#,
            b64(&[7; 48]),
            b64(&[9; 48])
        )
    }
    pub fn rsa_key(kid: &str, alg: &str, bits: usize) -> String {
        format!(
            r#"{{"kid":"{kid}","alg":"{alg}","n":"{}","e":"AQAB"}}"#,
            b64(&modulus(bits))
        )
    }
    pub fn pq_key(kid: &str) -> String {
        format!(
            r#"{{"kid":"{kid}","alg":"ML-DSA-65","pub":"{}"}}"#,
            b64(&[5; 1952])
        )
    }

    pub const BASE: &str = "https://monitor-12.hospital.example:8443/fhir";
    pub const ISSUER: &str = "https://login.hospital.example/realms/clinical";

    pub fn conf_text() -> String {
        format!(
            r#"{{
  "format": "nxsmart/1",
  "seq": 3,
  "base_url": "{BASE}",
  "issuer": "{ISSUER}",
  "authorization_endpoint": "https://login.hospital.example/authorize",
  "token_endpoint": "https://login.hospital.example/token",
  "capabilities": ["launch-standalone", "launch-ehr", "client-confidential-asymmetric", "permission-user", "permission-v2"],
  "grants": ["authorization_code", "client_credentials"],
  "max_token_seconds": 300,
  "keys": [{}],
  "clients": [{{"id": "rounds-app", "certs": ["{}", "{}"]}}, {{"id": "export_svc.1", "certs": ["{}"]}}]
}}"#,
            ec_key("2026-12"),
            hex(&CERT_A),
            hex(&CERT_A2),
            hex(&CERT_B)
        )
    }
}

mod conf {
    use super::sample::*;
    use super::smart_json;
    use super::smart_rs::*;

    fn code(text: &str) -> &'static str {
        match parse_conf(text.as_bytes()) {
            Ok(_) => "ok",
            Err(e) => {
                assert!(!e.message().is_empty());
                e.code()
            }
        }
    }

    #[test]
    fn smart_conf_accepts_the_design_example() {
        let c = parse_conf(conf_text().as_bytes()).ok().expect("accepted");
        assert_eq!(c.seq, 3);
        assert_eq!(c.base_url, BASE);
        assert_eq!(c.issuer, ISSUER);
        assert_eq!(c.max_token_seconds, 300);
        assert_eq!(c.keys[0].kid, "2026-12");
        assert!(matches!(c.keys[0].alg, Alg::Es384));
        assert!(matches!(&c.keys[0].key, PubKey::P384 { x, y } if x == &[7; 48] && y == &[9; 48]));
        assert_eq!(c.client_of(&CERT_A), Some(0));
        assert_eq!(c.client_of(&CERT_A2), Some(0));
        assert_eq!(c.client_of(&CERT_B), Some(1));
        assert_eq!(c.client_of(&STRANGER), None);
    }

    /// One change each, applied to the accepted example.
    #[test]
    fn smart_conf_refuses() {
        let good = conf_text();
        let with = |from: &str, to: &str| {
            assert!(good.contains(from), "no {from}");
            good.replacen(from, to, 1)
        };
        let keys = |k: &str| with(&ec_key("2026-12"), k);
        let caps = |c: &str| with("\"permission-v2\"", c);
        let clients = |c: &str| {
            let at = good.find("\"clients\"").unwrap();
            format!("{}\"clients\": [{c}]\n}}", &good[..at])
        };
        let client = |id: &str, certs: &[String]| {
            let list: Vec<String> = certs.iter().map(|c| format!("\"{c}\"")).collect();
            format!(r#"{{"id":"{id}","certs":[{}]}}"#, list.join(","))
        };
        let fp = |n: u8| hex(&[n; 32]);
        let https = |n: usize| format!("https://{}", "h".repeat(n - 8));
        let many = |n: u8| -> String {
            (0..n)
                .map(|i| client(&format!("c{i}"), &[fp(i)]))
                .collect::<Vec<_>>()
                .join(",")
        };
        let ks = |n: usize| {
            (0..n)
                .map(|i| ec_key(&format!("k{i}")))
                .collect::<Vec<_>>()
                .join(",")
        };
        let pad = |n: usize| format!("{good}{}", " ".repeat(n - good.len()));

        let table: Vec<(&str, String, &str)> = vec![
            ("size at limit", pad(CONF_MAX), "ok"),
            ("size over", pad(CONF_MAX + 1), "SM01"),
            ("not json", good.replace("]\n}", "]"), "SM01"),
            ("not an object", "[]".into(), "SM01"),
            ("repeated key", with("\"seq\": 3,", "\"seq\": 3, \"seq\": 3,"), "SM01"),
            ("format", with("nxsmart/1", "nxsmart/2"), "SM02"),
            ("no format", with("\"format\": \"nxsmart/1\",", ""), "SM02"),
            ("unknown key", with("\"seq\"", "\"note\": 1, \"seq\""), "SM03"),
            ("no issuer", with(&format!("\"issuer\": \"{ISSUER}\","), ""), "SM03"),
            ("no clients", with("\"clients\"", "\"client\""), "SM03"),
            ("http", with("\"https://login.hospital.example/token", "\"http://login.hospital.example/token"), "SM04"),
            ("base ends in slash", with("8443/fhir\"", "8443/fhir/\""), "SM04"),
            ("issuer ends in slash", with("realms/clinical\"", "realms/clinical/\""), "ok"),
            ("space", with("example/token", "example/to ken"), "SM04"),
            ("query", with("example/token", "example/token?a"), "SM04"),
            ("fragment", with("example/token", "example/token#a"), "SM04"),
            ("quote", with("example/token", "example/token\\\""), "SM04"),
            ("not ascii", with("example/token", "example/tok\u{e9}n"), "SM04"),
            ("no host", with("\"https://login.hospital.example/token\"", "\"https://\""), "SM04"),
            ("address 256", with("https://login.hospital.example/token", &https(256)), "ok"),
            ("address 257", with("https://login.hospital.example/token", &https(257)), "SM04"),
            ("address type", with("\"https://login.hospital.example/token\"", "7"), "SM04"),
            ("code grant without endpoint", with("\"authorization_endpoint\": \"https://login.hospital.example/authorize\",", ""), "SM04"),
            ("permission-patient", caps("\"permission-patient\""), "SM05"),
            ("context", caps("\"context-ehr-patient\""), "SM05"),
            ("sso", caps("\"sso-openid-connect\""), "SM05"),
            ("public client", caps("\"client-public\""), "SM05"),
            ("capability twice", caps("\"launch-ehr\""), "SM05"),
            ("capability type", caps("1"), "SM05"),
            ("other capabilities", caps("\"authorize-post\",\"client-confidential-symmetric\",\"permission-offline\",\"permission-v1\""), "ok"),
            ("grant", with("\"client_credentials\"", "\"password\""), "SM05"),
            ("no grant", with("[\"authorization_code\", \"client_credentials\"]", "[]"), "SM05"),
            ("launch without code grant", with("[\"authorization_code\", ", "["), "SM05"),
            ("seconds 59", with("300", "59"), "SM06"),
            ("seconds 60", with("300", "60"), "ok"),
            ("seconds 3600", with("300", "3600"), "ok"),
            ("seconds 3601", with("300", "3601"), "SM06"),
            ("seconds fraction", with("300", "300.0"), "SM06"),
            ("no key", keys(""), "SM07"),
            ("4 keys", keys(&ks(4)), "ok"),
            ("5 keys", keys(&ks(5)), "SM07"),
            ("kid twice", keys(&format!("{},{}", ec_key("a"), rsa_key("a", "RS256", 2048))), "SM07"),
            ("empty kid", keys(&ec_key("")), "SM07"),
            ("rsa 2047", keys(&rsa_key("a", "RS256", 2047)), "SM07"),
            ("rsa 2048", keys(&rsa_key("a", "RS256", 2048)), "ok"),
            ("rsa 4096", keys(&rsa_key("a", "RS384", 4096)), "ok"),
            ("rsa 4097", keys(&rsa_key("a", "RS384", 4097)), "SM07"),
            ("rsa exponent 1", keys(&rsa_key("a", "RS256", 2048).replace("AQAB", "AQ")), "SM07"),
            ("rsa exponent even", keys(&rsa_key("a", "RS256", 2048).replace("AQAB", "BA")), "SM07"),
            ("alg", keys(&ec_key("a").replace("ES384", "ES256")), "SM07"),
            ("ps256", keys(&rsa_key("a", "PS256", 2048)), "SM07"),
            ("key of another kind", keys(&ec_key("a").replace("ES384", "RS256")), "SM07"),
            ("private part", keys(&ec_key("a").replace("\"x\"", "\"d\":\"AA\",\"x\"")), "SM07"),
            ("short point", keys(&ec_key("a").replacen(&b64(&[7; 48]), &b64(&[7; 47]), 1)), "SM07"),
            ("ml-dsa", keys(&pq_key("a")), "ok"),
            ("ml-dsa short", keys(&pq_key("a").replace(&b64(&[5; 1952]), &b64(&[5; 1951]))), "SM07"),
            ("no client", clients(""), "SM08"),
            ("16 clients", clients(&many(16)), "ok"),
            ("17 clients", clients(&many(17)), "SM08"),
            ("client twice", clients(&format!("{},{}", client("a", &[fp(1)]), client("a", &[fp(2)]))), "SM08"),
            ("client id 64", clients(&client(&"a".repeat(64), &[fp(1)])), "ok"),
            ("client id 65", clients(&client(&"a".repeat(65), &[fp(1)])), "SM08"),
            ("client id empty", clients(&client("", &[fp(1)])), "SM08"),
            ("client id space", clients(&client("a b", &[fp(1)])), "SM08"),
            ("client key", clients(&client("a", &[fp(1)]).replace("certs", "cert")), "SM08"),
            ("no cert", clients(&client("a", &[])), "SM09"),
            ("4 certs", clients(&client("a", &[fp(1), fp(2), fp(3), fp(4)])), "ok"),
            ("5 certs", clients(&client("a", &[fp(1), fp(2), fp(3), fp(4), fp(5)])), "SM09"),
            ("cert of two clients", clients(&format!("{},{}", client("a", &[fp(1)]), client("b", &[fp(1)]))), "SM09"),
            ("cert short", clients(&client("a", &[fp(1)[..62].into()])), "SM09"),
            ("cert not hex", clients(&client("a", &[fp(1).replacen('0', "g", 1)])), "SM09"),
            ("cert upper case", clients(&client("a", &[fp(0xAB).to_uppercase()])), "ok"),
            ("seq negative", with("\"seq\": 3", "\"seq\": -1"), "SM10"),
            ("seq text", with("\"seq\": 3", "\"seq\": \"3\""), "SM10"),
            ("seq 2^53", with("\"seq\": 3", "\"seq\": 9007199254740992"), "ok"),
            ("seq over", with("\"seq\": 3", "\"seq\": 9007199254740993"), "SM10"),
        ];
        for (name, text, want) in table {
            assert_eq!(code(&text), want, "{name}");
        }
    }

    /// The console log withholds a line with "token" in it.
    #[test]
    fn smart_refusals_stay_in_the_log() {
        for e in [
            ConfError::Json,
            ConfError::Format,
            ConfError::Field,
            ConfError::Address,
            ConfError::Capability,
            ConfError::Number,
            ConfError::SigningKey,
            ConfError::Client,
            ConfError::Certificate,
            ConfError::Seq,
        ] {
            let line = format!(
                "medstream smart load: refused - {}: {}",
                e.code(),
                e.message()
            );
            assert!(
                !super::console_line::contains_sensitive(line.as_bytes()),
                "{line}"
            );
        }
    }

    #[test]
    fn log_tail_shows_each_line_once() {
        use super::console_line::tail_offset;
        let tail = |t: &str, n| t[tail_offset(t.as_bytes(), n)..].to_string();
        assert_eq!(tail("a\nb\nc\n", 2), "b\nc\n");
        assert_eq!(tail("a\nb\nc", 2), "b\nc");
        assert_eq!(tail("a\nb\n", 2), "a\nb\n");
        assert_eq!(tail("a\nb\n", 50), "a\nb\n");
        assert_eq!(tail("a\nb\n", 0), "");
        assert_eq!(tail("", 5), "");
        assert_eq!(tail(&"x\n".repeat(900), 3), "x\nx\nx\n");
    }

    #[test]
    fn smart_base64url_is_strict() {
        assert_eq!(base64url_decode(b"").as_deref(), Some(&b""[..]));
        assert_eq!(base64url_decode(b"_-8").as_deref(), Some(&[0xFF, 0xEF][..]));
        for n in 0..40u8 {
            let data: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37)).collect();
            assert_eq!(base64url_decode(b64(&data).as_bytes()), Some(data));
        }
        // Padding, the other alphabet, a lone character, spare bits set.
        for bad in ["_-8=", "/+8", "A", "AAAAA", "_-9", "AB", "A A", "AA\n"] {
            assert_eq!(base64url_decode(bad.as_bytes()), None, "{bad}");
        }
    }

    #[test]
    fn smart_discovery_document() {
        let c = parse_conf(conf_text().as_bytes()).ok().unwrap();
        let bytes = discovery(&c);
        let v = smart_json::parse(&bytes).expect("valid JSON");
        let list = |k: &str| -> Vec<String> {
            v.get(k)
                .unwrap()
                .as_arr()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().into())
                .collect()
        };
        assert_eq!(list("code_challenge_methods_supported"), ["S256"]);
        assert_eq!(
            list("grant_types_supported"),
            ["authorization_code", "client_credentials"]
        );
        assert_eq!(list("capabilities").len(), 5);
        assert_eq!(
            v.get("token_endpoint").unwrap().as_str(),
            Some("https://login.hospital.example/token")
        );
        assert_eq!(
            v.get("authorization_endpoint").unwrap().as_str(),
            Some("https://login.hospital.example/authorize")
        );
        let text = String::from_utf8(bytes).unwrap();
        for private in [
            "rounds-app",
            "export_svc",
            &hex(&CERT_A),
            "2026-12",
            &b64(&[7; 48]),
        ] {
            assert!(!text.contains(private), "{private}");
        }

        let service_only = conf_text()
            .replace(
                "\"authorization_endpoint\": \"https://login.hospital.example/authorize\",",
                "",
            )
            .replace("\"authorization_code\", ", "")
            .replace("\"launch-standalone\", \"launch-ehr\", ", "");
        let c = parse_conf(service_only.as_bytes()).ok().unwrap();
        let v = smart_json::parse(&discovery(&c)).unwrap();
        assert!(v.get("authorization_endpoint").is_none());
        assert!(v.get("code_challenge_methods_supported").is_some());
    }

    /// The design's table "Who needs a token", every row and column.
    #[test]
    fn smart_gate_table() {
        let c = parse_conf(conf_text().as_bytes()).ok().unwrap();
        let g = |on, only, f: &FileState<'_>, cert: &[u8; 32]| match gate(on, only, f, cert) {
            Gate::CertOnly => "cert".to_string(),
            Gate::Token(i) => format!("token {i}"),
            Gate::Refuse(r) => r.resource().to_string(),
        };
        let valid = FileState::Valid(&c);
        for only in [false, true] {
            // SMART off: `only` changes nothing.
            assert_eq!(g(false, only, &FileState::None, &CERT_A), "cert");
            assert_eq!(g(false, only, &valid, &CERT_A), "fhir/smart/off");
            assert_eq!(g(false, only, &valid, &STRANGER), "cert");
            // SMART on.
            assert_eq!(g(true, only, &valid, &CERT_A), "token 0");
            assert_eq!(g(true, only, &valid, &CERT_B), "token 1");
            for cert in [&CERT_A, &STRANGER] {
                assert_eq!(g(true, only, &FileState::None, cert), "fhir/smart/no-file");
                for on in [false, true] {
                    assert_eq!(g(on, only, &FileState::Damaged, cert), "fhir/smart/damaged");
                    // The file system did not mount: nobody can say whether a
                    // file named this client (branch review 2026-12-23).
                    assert_eq!(g(on, only, &FileState::Unknown, cert), "fhir/smart/unknown");
                }
            }
        }
        assert_eq!(g(true, false, &valid, &STRANGER), "cert");
        assert_eq!(g(true, true, &valid, &STRANGER), "fhir/smart/not-listed");
    }

    /// What `smart remove` opens depends on the switch: with SMART on and no
    /// file nobody reads.
    #[test]
    fn smart_removed_text_follows_the_switch() {
        assert!(removed_text(false).contains("read with only their certificate again"));
        assert!(removed_text(true).contains("every remote patient read is refused"));
        assert!(!removed_text(true).contains("can read"));
    }

    #[test]
    fn smart_reason_replies() {
        use Reason::*;
        let bad = Some("Bearer error=\"invalid_token\"");
        for (r, name, status, challenge) in [
            (Off, "off", 403, None),
            (NotListed, "not-listed", 403, None),
            (NoFile, "no-file", 503, None),
            (Damaged, "damaged", 503, None),
            (Unknown, "unknown", 503, None),
            (NoClock, "no-clock", 503, None),
            (NoToken, "missing", 401, Some("Bearer")),
            (Malformed, "malformed", 401, bad),
            (Alg, "alg", 401, bad),
            (Key, "key", 401, bad),
            (Signature, "signature", 401, bad),
            (Issuer, "issuer", 401, bad),
            (Audience, "audience", 401, bad),
            (Time, "time", 401, bad),
            (Client, "client", 401, bad),
            (Binding, "binding", 401, bad),
            (
                Scope,
                "scope",
                403,
                Some("Bearer error=\"insufficient_scope\""),
            ),
        ] {
            assert_eq!(r.resource(), format!("fhir/smart/{name}"));
            // The logs withhold a line that holds one of these words, and
            // the operator needs the reason (QEMU 2026-12-23).
            assert!(!super::console_line::contains_sensitive(name.as_bytes()));
            assert_eq!((r.status(), r.challenge()), (status, challenge), "{name}");
        }
    }
}

mod token {
    use super::sample::*;
    use super::smart_rs::*;
    use std::cell::Cell;

    const NOW: u64 = 1_798_041_700;
    const HEADER: &str = r#"{"alg":"ES384","kid":"2026-12","typ":"at+jwt"}"#;

    fn conf() -> Conf {
        parse_conf(conf_text().as_bytes()).ok().unwrap()
    }
    fn conf_with_keys(keys: &str) -> Conf {
        parse_conf(conf_text().replace(&ec_key("2026-12"), keys).as_bytes())
            .ok()
            .unwrap()
    }
    fn claims() -> String {
        format!(
            r#"{{"iss":"{ISSUER}","aud":"{BASE}","iat":1798041600,"exp":1798041900,"client_id":"rounds-app","sub":"dr-7","scope":"user/Patient.rs openid"}}"#
        )
    }
    fn jwt(header: &str, claims: &str) -> String {
        format!(
            "{}.{}.{}",
            b64(header.as_bytes()),
            b64(claims.as_bytes()),
            b64(b"sig")
        )
    }
    fn run_at(c: &Conf, token: &str, now: Option<u64>) -> Result<Grant, Reason> {
        check_token(c, 0, &CERT_A, token.as_bytes(), now, &|_, _, _| true)
    }
    fn why(r: Result<Grant, Reason>) -> &'static str {
        match r {
            Ok(_) => "ok",
            Err(e) => e.resource().strip_prefix("fhir/smart/").unwrap(),
        }
    }
    fn claims_with(from: &str, to: &str) -> String {
        let c = claims();
        assert!(c.contains(from), "no {from}");
        c.replacen(from, to, 1)
    }

    #[test]
    fn smart_bearer_header() {
        type H<'a> = (&'a [u8], &'a [u8]);
        let one = |v: &'static str| {
            let h: [H; 2] = [(b"Host", b"x"), (b"Authorization", v.as_bytes())];
            bearer(&h).map(|t| String::from_utf8(t.to_vec()).unwrap())
        };
        assert_eq!(one("Bearer x.y.z"), Ok("x.y.z".into()));
        assert_eq!(one("bearer x.y.z"), Ok("x.y.z".into()));
        assert_eq!(one("BEARER   x.y.z "), Ok("x.y.z".into()));
        let lower: [H; 1] = [(b"authorization", b"bearer x")];
        assert_eq!(bearer(&lower), Ok(&b"x"[..]));

        assert_eq!(bearer(&[]), Err(Reason::NoToken));
        assert_eq!(one("Basic QQ=="), Err(Reason::NoToken));
        assert_eq!(one("Bearerx"), Err(Reason::NoToken));
        for v in ["", "Bearer", "Bearer ", "Bearer a b"] {
            assert_eq!(one(v), Err(Reason::Malformed), "{v:?}");
        }
        let two: [H; 2] = [
            (b"Authorization", b"Bearer x"),
            (b"authorization", b"Bearer x"),
        ];
        assert_eq!(bearer(&two), Err(Reason::Malformed));
        for (n, ok) in [(TOKEN_MAX, true), (TOKEN_MAX + 1, false)] {
            let v = format!("Bearer {}", "a".repeat(n));
            let h: [H; 1] = [(b"Authorization", v.as_bytes())];
            assert_eq!(bearer(&h).is_ok(), ok);
        }
    }

    #[test]
    fn smart_token_accepts() {
        let c = conf();
        for (name, header, claims) in [
            ("plain", HEADER.to_string(), claims()),
            (
                "aud list",
                HEADER.into(),
                claims_with(&format!("\"{BASE}\""), &format!("[\"x\",\"{BASE}\"]")),
            ),
            ("azp only", HEADER.into(), claims_with("client_id", "azp")),
            (
                "both names",
                HEADER.into(),
                claims_with("\"client_id\"", "\"azp\":\"rounds-app\",\"client_id\""),
            ),
            (
                "no typ",
                HEADER.replace(",\"typ\":\"at+jwt\"", ""),
                claims(),
            ),
            (
                "long typ",
                HEADER.replace("at+jwt", "application/at+jwt"),
                claims(),
            ),
            ("JWT", HEADER.replace("at+jwt", "JWT"), claims()),
            (
                "x5t header",
                HEADER.replace("\"alg\"", "\"x5t\":\"AA\",\"alg\""),
                claims(),
            ),
            (
                "cnf",
                HEADER.into(),
                claims_with(
                    "\"sub\"",
                    &format!("\"cnf\":{{\"x5t#S256\":\"{}\"}},\"sub\"", b64(&CERT_A)),
                ),
            ),
            (
                "unused claims",
                HEADER.into(),
                claims_with(
                    "\"sub\"",
                    "\"x\":1.5,\"realm_access\":{\"roles\":[\"a\"]},\"auth_time\":1e9,\"sub\"",
                ),
            ),
            (
                "nbf",
                HEADER.into(),
                claims_with("\"sub\"", "\"nbf\":1798041600,\"sub\""),
            ),
        ] {
            assert_eq!(
                why(run_at(&c, &jwt(&header, &claims), Some(NOW))),
                "ok",
                "{name}"
            );
        }
        let g = run_at(&c, &jwt(HEADER, &claims()), Some(NOW)).ok().unwrap();
        assert!(g.scopes.allows("Patient", true) && !g.scopes.allows("Encounter", true));
        assert_eq!(g.sub.as_deref(), Some("dr-7"));
        // A service has no person behind it.
        let service = claims_with("user/", "system/");
        let g = run_at(&c, &jwt(HEADER, &service), Some(NOW)).ok().unwrap();
        assert_eq!(g.sub, None);
    }

    #[test]
    fn smart_token_refuses() {
        let c = conf();
        let head = |from: &str, to: &str| {
            assert!(HEADER.contains(from), "no {from}");
            jwt(&HEADER.replacen(from, to, 1), &claims())
        };
        let body = |from: &str, to: &str| jwt(HEADER, &claims_with(from, to));
        let good = jwt(HEADER, &claims());
        let extra = |name: &str| head("\"alg\"", &format!("\"{name}\":[\"a\"],\"alg\""));
        for (name, token, want) in [
            ("alg none", head("ES384", "none"), "alg"),
            ("alg HS256", head("ES384", "HS256"), "alg"),
            ("alg ES256", head("ES384", "ES256"), "alg"),
            ("alg of another key", head("ES384", "RS256"), "alg"),
            ("no alg", head("\"alg\":\"ES384\",", ""), "alg"),
            ("unknown kid", head("2026-12", "2026-11"), "key"),
            ("no kid", head("\"kid\":\"2026-12\",", ""), "key"),
            ("id token type", head("at+jwt", "id+jwt"), "malformed"),
            ("typ number", head("\"at+jwt\"", "1"), "malformed"),
            ("crit", extra("crit"), "malformed"),
            ("jku", extra("jku"), "malformed"),
            ("jwk", extra("jwk"), "malformed"),
            ("x5u", extra("x5u"), "malformed"),
            (
                "header key twice",
                head("\"alg\"", "\"alg\":\"ES384\",\"alg\""),
                "malformed",
            ),
            ("header not object", jwt("[]", &claims()), "malformed"),
            ("claims not object", jwt(HEADER, "[]"), "malformed"),
            (
                "claim twice",
                body("\"sub\"", "\"aud\":\"x\",\"sub\""),
                "malformed",
            ),
            (
                "two parts",
                good.rsplit_once('.').unwrap().0.into(),
                "malformed",
            ),
            ("four parts", format!("{good}.AA"), "malformed"),
            (
                "empty signature",
                format!("{}.", good.rsplit_once('.').unwrap().0),
                "malformed",
            ),
            ("padding", format!("{good}="), "malformed"),
            ("empty", String::new(), "malformed"),
            (
                "too long",
                format!("{good}{}", "A".repeat(TOKEN_MAX)),
                "malformed",
            ),
            ("issuer", body("realms/clinical", "realms/other"), "issuer"),
            (
                "issuer slash",
                body("realms/clinical", "realms/clinical/"),
                "issuer",
            ),
            ("no issuer", body("\"iss\"", "\"xiss\""), "issuer"),
            ("audience", body("monitor-12", "monitor-13"), "audience"),
            (
                "audience slash",
                body("8443/fhir", "8443/fhir/"),
                "audience",
            ),
            (
                "audience list",
                body(&format!("\"{BASE}\""), "[\"a\",\"b\"]"),
                "audience",
            ),
            ("no audience", body("\"aud\"", "\"xaud\""), "audience"),
            ("no exp", body("\"exp\"", "\"xexp\""), "time"),
            ("no iat", body("\"iat\"", "\"xiat\""), "time"),
            ("fractional exp", body("1798041900", "1798041900.5"), "time"),
            ("text exp", body("1798041900", "\"1798041900\""), "time"),
            ("text nbf", body("\"sub\"", "\"nbf\":\"1\",\"sub\""), "time"),
            (
                "another client",
                body("rounds-app", "export_svc.1"),
                "client",
            ),
            ("no client", body("\"client_id\"", "\"x\""), "client"),
            (
                "names differ",
                body("\"client_id\"", "\"azp\":\"export_svc.1\",\"client_id\""),
                "client",
            ),
            (
                "azp not text",
                body("\"client_id\"", "\"azp\":1,\"client_id\""),
                "client",
            ),
            (
                "another cert",
                body(
                    "\"sub\"",
                    &format!("\"cnf\":{{\"x5t#S256\":\"{}\"}},\"sub\"", b64(&CERT_B)),
                ),
                "binding",
            ),
            (
                "cert not text",
                body("\"sub\"", "\"cnf\":{\"x5t#S256\":1},\"sub\""),
                "binding",
            ),
            (
                "bound to another kind of key",
                body("\"sub\"", "\"cnf\":{\"jkt\":\"AA\"},\"sub\""),
                "binding",
            ),
            ("no scope", body("\"scope\"", "\"x\""), "malformed"),
            (
                "scope list",
                body("\"user/Patient.rs openid\"", "[\"user/Patient.rs\"]"),
                "malformed",
            ),
        ] {
            assert_eq!(why(run_at(&c, &token, Some(NOW))), want, "{name}");
        }
    }

    #[test]
    fn smart_token_time_limits() {
        let c = conf();
        let (iat, exp) = (1_798_041_600u64, 1_798_041_900u64);
        let at = |now| why(run_at(&c, &jwt(HEADER, &claims()), Some(now)));
        assert_eq!(at(exp + 59), "ok");
        assert_eq!(at(exp + 60), "time");
        assert_eq!(at(iat - 60), "ok");
        assert_eq!(at(iat - 61), "time");
        let nbf = |n: u64| {
            let t = claims_with("\"sub\"", &format!("\"nbf\":{n},\"sub\""));
            why(run_at(&c, &jwt(HEADER, &t), Some(NOW)))
        };
        assert_eq!(nbf(NOW + 60), "ok");
        assert_eq!(nbf(NOW + 61), "time");
        let ends = |n: u64| {
            let t = claims_with("1798041900", &n.to_string());
            why(run_at(&c, &jwt(HEADER, &t), Some(iat)))
        };
        assert_eq!(ends(iat + 300), "ok");
        assert_eq!(ends(iat + 301), "time");
        assert_eq!(ends(iat - 1), "time");
        assert_eq!(ends(i64::MAX as u64), "time");
        // Extremes must not overflow.
        let t = claims_with("1798041600", "-9223372036854775808");
        assert_eq!(why(run_at(&c, &jwt(HEADER, &t), Some(NOW))), "time");
        assert_eq!(
            why(run_at(&c, &jwt(HEADER, &claims()), Some(u64::MAX))),
            "time"
        );
        assert_eq!(why(run_at(&c, &jwt(HEADER, &claims()), None)), "no-clock");
    }

    /// No claim is judged before the signature: a forged token learns
    /// nothing, and the verifier sees exactly the bytes that were signed.
    #[test]
    fn smart_token_signature_first() {
        let c = conf();
        let token = jwt(HEADER, "not even JSON");
        let calls = Cell::new(0);
        let r = check_token(
            &c,
            0,
            &CERT_A,
            token.as_bytes(),
            Some(NOW),
            &|k, signed, sig| {
                calls.set(calls.get() + 1);
                assert_eq!(k.kid, "2026-12");
                assert_eq!(signed, token.rsplit_once('.').unwrap().0.as_bytes());
                assert_eq!(sig, b"sig");
                false
            },
        );
        assert_eq!(why(r), "signature");
        assert_eq!(calls.get(), 1);
        let r = check_token(
            &c,
            0,
            &CERT_A,
            head_none().as_bytes(),
            Some(NOW),
            &|_, _, _| panic!("no key may be tried"),
        );
        assert_eq!(why(r), "alg");
    }
    fn head_none() -> String {
        jwt(&HEADER.replace("ES384", "none"), &claims())
    }

    #[test]
    fn smart_token_two_keys() {
        let old = jwt(HEADER, &claims());
        let new = jwt(
            &HEADER
                .replace("2026-12", "2027-01")
                .replace("ES384", "RS256"),
            &claims(),
        );
        let new_key = rsa_key("2027-01", "RS256", 2048);
        let both = conf_with_keys(&format!("{},{new_key}", ec_key("2026-12")));
        assert_eq!(why(run_at(&both, &old, Some(NOW))), "ok");
        assert_eq!(why(run_at(&both, &new, Some(NOW))), "ok");
        let after = conf_with_keys(&new_key);
        assert_eq!(why(run_at(&after, &old, Some(NOW))), "key");
        assert_eq!(why(run_at(&after, &new, Some(NOW))), "ok");
    }

    #[test]
    fn smart_scopes() {
        let rs = |s: &str| {
            let s = Scopes::parse(s);
            (s.allows("Patient", false), s.allows("Patient", true))
        };
        assert_eq!(rs("user/Patient.r"), (true, false));
        assert_eq!(rs("user/Patient.s"), (false, true));
        for both in [
            "user/Patient.rs",
            "user/Patient.cruds",
            "user/Patient.read",
            "user/Patient.*",
            "system/*.rs",
            "system/*.read",
            "user/*.*",
            "user/Patient.r system/Patient.s",
            "openid  user/Patient.rs",
            " user/Patient.rs ",
        ] {
            assert_eq!(rs(both), (true, true), "{both}");
        }
        for none in [
            "",
            "openid",
            "launch/patient",
            "user/Patient.sr",
            "user/Patient.rr",
            "user/Patient.c",
            "user/Patient.write",
            "user/Patient.",
            "user/Patient",
            "user/.rs",
            "patient/Patient.rs",
            "patient/*.read",
            "user/Observation.rs",
            "user/Patient.rs?gender=male",
            "user/patient.rs",
            "User/Patient.rs",
            "user/Patient.READ",
            "xuser/Patient.rs",
            "user/Patient.rs\tx",
        ] {
            assert_eq!(rs(none), (false, false), "{none}");
        }
        let all = Scopes::parse("system/*.rs");
        for t in [
            "Patient",
            "Encounter",
            "Observation",
            "ServiceRequest",
            "Practitioner",
            "Organization",
            "Location",
            "Specimen",
            "Provenance",
        ] {
            assert!(all.allows(t, false) && all.allows(t, true));
        }
    }
}

/// The real signature code against tokens the Python `cryptography` package
/// signed (`tests/fixtures/smart/make_fixtures.py`).
mod signature {
    use super::sample::CERT_A;
    use super::smart_rs::*;
    use super::smart_sig::{key_works, verify};

    const CONF: &[u8] = include_bytes!("fixtures/smart/smart.conf");
    const RS256: &str = include_str!("fixtures/smart/rs256.jwt");
    const RS384: &str = include_str!("fixtures/smart/rs384.jwt");
    const ES384: &str = include_str!("fixtures/smart/es384.jwt");
    const ES384_DER: &str = include_str!("fixtures/smart/es384-der.jwt");
    const ML_DSA: &str = include_str!("fixtures/smart/ml-dsa-65.jwt");

    fn conf() -> Conf {
        parse_conf(CONF).ok().expect("fixture settings file")
    }
    fn check(c: &Conf, token: &str) -> Result<(), Reason> {
        check_token(
            c,
            0,
            &CERT_A,
            token.trim_end().as_bytes(),
            Some(1_798_041_700),
            &verify,
        )
        .map(|_| ())
    }
    fn parts(token: &str) -> (&str, Vec<u8>) {
        let (signed, sig) = token.trim_end().rsplit_once('.').unwrap();
        (signed, base64url_decode(sig.as_bytes()).unwrap())
    }

    #[test]
    fn smart_sig_accepts_each_algorithm() {
        let c = conf();
        for t in [RS256, RS384, ES384, ML_DSA] {
            assert_eq!(check(&c, t), Ok(()));
        }
    }

    #[test]
    fn smart_sig_refuses() {
        let c = conf();
        for (key, t) in c.keys.iter().zip([RS256, RS384, ES384, ML_DSA]) {
            let (signed, sig) = parts(t);
            assert!(verify(key, signed.as_bytes(), &sig), "{}", key.kid);
            // One bit in the header, in the claims, in the signature.
            for at in [3, signed.len() - 3] {
                let mut other = signed.as_bytes().to_vec();
                other[at] ^= 1;
                assert!(!verify(key, &other, &sig), "{} byte {at}", key.kid);
            }
            for at in [0, sig.len() / 2, sig.len() - 1] {
                let mut other = sig.clone();
                other[at] ^= 1;
                assert!(
                    !verify(key, signed.as_bytes(), &other),
                    "{} sig {at}",
                    key.kid
                );
            }
            // One byte short, one too many, none, all zero.
            assert!(!verify(key, signed.as_bytes(), &sig[..sig.len() - 1]));
            assert!(!verify(key, signed.as_bytes(), &[&sig[..], &[0]].concat()));
            assert!(!verify(key, signed.as_bytes(), &[]));
            assert!(!verify(key, signed.as_bytes(), &vec![0; sig.len()]));
            // Another key's signature.
            for (other, t2) in c.keys.iter().zip([RS256, RS384, ES384, ML_DSA]) {
                if other.kid != key.kid {
                    assert!(!verify(key, signed.as_bytes(), &parts(t2).1));
                }
            }
        }
        // JOSE wants r || s; the same signature in DER is refused.
        assert_eq!(check(&c, ES384_DER), Err(Reason::Signature));
    }

    /// An RS256 signature must not pass because the key says RS384.
    #[test]
    fn smart_sig_uses_the_keys_digest() {
        let mut c = conf();
        c.keys[0].alg = Alg::Rs384;
        let (signed, sig) = parts(RS256);
        assert!(!verify(&c.keys[0], signed.as_bytes(), &sig));
        // The kind of key and the algorithm must fit each other.
        c.keys[2].alg = Alg::Rs256;
        let (signed, sig) = parts(ES384);
        assert!(!verify(&c.keys[2], signed.as_bytes(), &sig));
    }

    /// `load` tries the keys, so a bad one is named there and not by every
    /// later token.
    #[test]
    fn smart_sig_tries_the_keys() {
        let mut c = conf();
        assert!(c.keys.iter().all(key_works));
        if let PubKey::P384 { y, .. } = &mut c.keys[2].key {
            y[47] ^= 1;
        }
        assert!(!key_works(&c.keys[2]));
        for change in [0, 1] {
            let mut c = conf();
            if let PubKey::Rsa { n, e } = &mut c.keys[0].key {
                if change == 0 {
                    *n.last_mut().unwrap() &= !1; // no RSA modulus is even
                } else {
                    *e = vec![2];
                }
            }
            assert!(!key_works(&c.keys[0]), "{change}");
        }
        c.keys[3].alg = Alg::Es384;
        assert!(!key_works(&c.keys[3]));
    }

    #[test]
    fn smart_sig_refuses_a_point_off_the_curve() {
        let mut c = conf();
        if let PubKey::P384 { y, .. } = &mut c.keys[2].key {
            y[47] ^= 1;
        }
        assert_eq!(check(&c, ES384), Err(Reason::Signature));
    }
}

mod request {
    use super::fhir_uscore::{needs, posted_search, Rt};
    use super::req_buf::release_front;

    #[test]
    fn smart_needs() {
        let n = |t: &str| needs(t.as_bytes());
        assert_eq!(n("/fhir/Patient/x"), Some(vec![(Rt::Patient, false)]));
        assert_eq!(n("/fhir/Patient?name=a"), Some(vec![(Rt::Patient, true)]));
        assert_eq!(n("/fhir/Patient"), Some(vec![(Rt::Patient, true)]));
        // `_id` finds one record, but by searching.
        assert_eq!(n("/fhir/Patient?_id=x"), Some(vec![(Rt::Patient, true)]));
        let with_patient = Some(vec![(Rt::Observation, true), (Rt::Patient, false)]);
        for t in [
            "/fhir/Observation?_include=Observation:patient",
            "/fhir/Observation?%5Finclude=Observation%3Apatient",
            "/fhir/Observation?_count=1&_%69nclude=Observation:patient",
        ] {
            assert_eq!(n(t), with_patient, "{t}");
        }
        assert_eq!(
            n("/fhir/Encounter?_revinclude=Provenance:target"),
            Some(vec![(Rt::Encounter, true), (Rt::Provenance, false)])
        );
        assert_eq!(
            n("/fhir/Encounter?_include=Encounter:patient&_revinclude=Provenance:target"),
            Some(vec![
                (Rt::Encounter, true),
                (Rt::Patient, false),
                (Rt::Provenance, false)
            ])
        );
        let posted = posted_search(
            b"/fhir/Observation/_search",
            b"_include=Observation%3Apatient",
        );
        assert_eq!(needs(&posted.unwrap()), with_patient);
        for t in [
            "/fhir/Patient?nonsense=1",
            "/fhir/Patient/a/b",
            "/fhir/Nothing/x",
            "/other",
        ] {
            assert_eq!(n(t), None, "{t}");
        }
    }

    /// Every type a request can need has a name the scope parser knows.
    #[test]
    fn smart_scope_types_are_the_served_types() {
        for rt in Rt::ALL {
            let s = super::smart_rs::Scopes::parse(&format!("user/{}.rs", rt.name()));
            assert!(s.allows(rt.name(), true), "{}", rt.name());
        }
    }

    /// An access token must not stay in the listener's buffer.
    #[test]
    fn smart_request_bytes_are_wiped() {
        let mut buf = [0u8; 40];
        for (i, b) in buf.iter_mut().enumerate().take(30) {
            *b = i as u8 + 1;
        }
        assert_eq!(release_front(&mut buf, 30, 10), 20);
        let kept: Vec<u8> = (11..=30).collect();
        assert_eq!(buf[..20], kept[..]);
        assert_eq!(buf[20..], [0; 20]);
        // All of it, more than there is, and a length past the buffer.
        assert_eq!(release_front(&mut buf, 20, 20), 0);
        assert_eq!(buf, [0; 40]);
        buf[0] = 9;
        assert_eq!(release_front(&mut buf, 1, 99), 0);
        assert_eq!(buf, [0; 40]);
        assert_eq!(release_front(&mut buf, 99, 0), 40);
    }
}

mod highest {
    use super::smart_rs::highest_seq;

    fn have(t: &str) -> Result<Option<Vec<u8>>, ()> {
        Ok(Some(t.as_bytes().to_vec()))
    }

    #[test]
    fn smart_highest_seq_survives_one_bad_copy() {
        let none = || Ok(None);
        assert_eq!(highest_seq(&[none(), none()], None), Some(0));
        assert_eq!(highest_seq(&[have("8\n"), have("8\n")], Some(8)), Some(8));
        // A power cut between the two writes: the larger one counts.
        assert_eq!(highest_seq(&[have("9\n"), have("8\n")], Some(8)), Some(9));
        for bad in [
            Err(()),
            have(""),
            have("x"),
            have("-1"),
            Ok(Some(vec![0xFF])),
        ] {
            assert_eq!(highest_seq(&[bad.clone(), have("8\n")], None), Some(8));
            assert_eq!(highest_seq(&[have("8\n"), bad.clone()], None), Some(8));
            assert_eq!(highest_seq(&[bad.clone(), none()], Some(8)), Some(8));
            // Nothing readable is left: not "none yet".
            assert_eq!(highest_seq(&[bad.clone(), none()], None), None);
            assert_eq!(highest_seq(&[bad.clone(), bad], None), None);
        }
    }
}

mod paths {
    use super::fs_write_policy::*;

    /// The installed file is trusted at boot because only the kernel can
    /// have written it; the upload folder is not the agent's to touch.
    #[test]
    fn smart_paths_are_protected() {
        let rw: Vec<AclEntry> = ["rw /etc/", "rw /var/"]
            .iter()
            .map(|l| parse_acl_line(l).unwrap())
            .collect();
        for p in [
            "/etc/agentic/medical/smart",
            "/etc/agentic/medical/smart/smart.conf",
            "/etc//agentic/medical/smart/seq",
            "/etc/agentic/medical/smart/seq2",
            "/etc/agentic/medical",
        ] {
            assert!(!operator_write_allowed(&rw, p), "{p}");
        }
        assert!(operator_write_allowed(&rw, "/etc/agentic/medical/smart2"));
        for p in [
            "/var/nxsmart",
            "/var/nxsmart/incoming",
            "/var/nxsmart/incoming/smart.conf",
            "/var//nxsmart/incoming/smart.conf.sig",
        ] {
            assert!(app_program_target(p), "{p}");
            assert!(operator_write_allowed(&rw, p), "{p}");
        }
        assert!(!app_program_target("/var/nxsmart2/a"));
    }
}

/// A token made by a real authorization server (`make test-smart-keycloak`).
mod external {
    use super::smart_rs::*;

    /// Reads SMART_CONF, SMART_TOKEN (paths), SMART_CERT (hex) and SMART_WANT
    /// (`ok:<type>` or an audit reason).  `tools/fhir_check/keycloak.py`
    /// runs it with `--ignored`; without them it fails.
    #[test]
    #[ignore = "needs a token from a real server (make test-smart-keycloak)"]
    fn smart_external_token() {
        let var = |n: &str| std::env::var(n).unwrap_or_else(|_| panic!("{n} is not set"));
        let (conf, token) = (var("SMART_CONF"), var("SMART_TOKEN"));
        let (cert, want) = (var("SMART_CERT"), var("SMART_WANT"));
        let conf = parse_conf(&std::fs::read(conf).unwrap()).expect("settings file");
        let token = std::fs::read(token).unwrap();
        let mut fp = [0u8; 32];
        for (i, b) in fp.iter_mut().enumerate() {
            *b = u8::from_str_radix(&cert[2 * i..2 * i + 2], 16).unwrap();
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let client = conf.client_of(&fp).expect("the file names this client");
        let got = check_token(
            &conf,
            client,
            &fp,
            token.trim_ascii_end(),
            Some(now),
            &super::smart_sig::verify,
        );
        match (got, want.strip_prefix("ok:")) {
            (Ok(g), Some(rtype)) => assert!(g.scopes.allows(rtype, false), "scope"),
            (Err(r), None) => assert_eq!(r.resource(), format!("fhir/smart/{want}")),
            (Ok(_), None) => panic!("accepted, expected {want}"),
            (Err(r), Some(_)) => panic!("refused: {}", r.resource()),
        }
    }
}
