//! Declaration parser against the fixtures the host tool packed
//! (`tests/fixtures/nxgroup/make_fixtures.py`).  A fixture named
//! `bad_GRnn_*` must be refused with that code; `ok_*` must parse.

use nxgroup::decl::{Decl, DeclError, LineDecl, Storage};
use nxgroup::*;
use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/nxgroup")
}

fn load(name: &str) -> Vec<u8> {
    std::fs::read(dir().join(name)).unwrap()
}

fn code(e: DeclError) -> String {
    format!("{e:?}")[..4].to_string()
}

#[test]
fn every_fixture_gives_its_code() {
    let mut ok = 0;
    let mut bad = 0;
    for f in std::fs::read_dir(dir()).unwrap() {
        let p = f.unwrap().path();
        if p.extension().is_none_or(|e| e != "nxgr") {
            continue;
        }
        let name = p.file_stem().unwrap().to_str().unwrap().to_string();
        let bytes = std::fs::read(&p).unwrap();
        let r = Decl::parse(&bytes);
        if let Some(rest) = name.strip_prefix("bad_") {
            assert_eq!(r.err().map(code).as_deref(), Some(&rest[..4]), "{name}");
            bad += 1;
        } else {
            assert!(r.is_ok(), "{name}: {:?}", r.err());
            ok += 1;
        }
    }
    assert!(ok >= 4 && bad >= 9, "fixtures missing: {ok} ok, {bad} bad");
}

#[test]
fn dual_arbiter_fields() {
    let bytes = load("ok_dual_arbiter.nxgr");
    let d = Decl::parse(&bytes).unwrap();
    assert_eq!(d.group(), "theatre-2");
    assert_eq!(d.member_count(), 2);
    let m = d.member(1).unwrap();
    assert_eq!(m.id, MemberId(2));
    assert_eq!(m.ipv4, [10, 0, 0, 12]);
    assert_eq!(m.ipv4_second, Some([192, 168, 77, 2]));
    assert_eq!(m.cert_fp, [0x22; 32]);
    assert!(d.member(2).is_none());
    let hw = d.peer_hw();
    assert_eq!(
        hw.fence,
        Some(LineDecl {
            bus: 3,
            pin: 12,
            active_high: false
        })
    );
    assert_eq!(
        hw.select,
        Some(LineDecl {
            bus: 3,
            pin: 14,
            active_high: true
        })
    );
    assert_eq!(hw.alive, None);
    assert_eq!(hw.storage, Storage::Separate);
    let o = d.outputs();
    assert_eq!(o.service_ipv4, [10, 0, 0, 10]);
    assert!(o.display);
    assert_eq!(o.listeners, 0b0101);

    let cfg = d.config_for(MemberId(2), [5; 32]).unwrap();
    assert_eq!(cfg.me, MemberId(2));
    assert_eq!(cfg.witness, WitnessKind::VendorArbiter);
    assert!(cfg.has_fence);
    assert_eq!(cfg.timing.lease_ms, 1000);
    assert_eq!(cfg.members[..2], [Some(MemberId(1)), Some(MemberId(2))]);
    assert_eq!(cfg.decl_hash, [5; 32]);
    assert_eq!(
        d.config_for(MemberId(9), [5; 32]).err(),
        Some(DeclError::GR06UnknownMe)
    );
}

#[test]
fn witness_member_and_no_auto() {
    let bytes = load("ok_three_boards.nxgr");
    let d = Decl::parse(&bytes).unwrap();
    let cfg = d.config_for(MemberId(1), [0; 32]).unwrap();
    let g = Group::new(cfg, Persisted::default(), 1, 0);
    assert!(g.auto_takeover());

    let bytes = load("ok_dual_none.nxgr");
    let cfg = Decl::parse(&bytes)
        .unwrap()
        .config_for(MemberId(1), [0; 32])
        .unwrap();
    assert!(!Group::new(cfg, Persisted::default(), 1, 0).auto_takeover());
}

#[test]
fn no_length_panics() {
    let bytes = load("ok_three_boards.nxgr");
    for n in 0..bytes.len() {
        assert!(Decl::parse(&bytes[..n]).is_err());
    }
    let mut long = bytes.clone();
    long.push(0);
    assert_eq!(Decl::parse(&long).err(), Some(DeclError::GR03Truncated));
}
