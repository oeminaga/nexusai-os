//! Host tests for `fs salvage` (2026-11-27, PRODUCTION_READINESS blocker 9):
//! the REAL `src/kernel/fs.rs` (and through it the real pure leaf
//! `src/kernel/efs2_salvage.rs`, its `#[path]` child) against a mock
//! virtio-blk device that COUNTS every write.
//!
//! Replay rule 3 refuses a log with a lost record in the middle; the boot
//! degrades.  These tests build exactly that volume (a hole injected into a
//! slot that a later record follows, the same fault the binding review's
//! `fs_v6_records_are_bound_to_slot_and_volume` uses) and prove: the normal
//! mount fails at `log-replay`; `status` counts are right; the salvage mount
//! exposes exactly the prefix's files with their bytes; extent-backed files
//! read as errors; the view is a SEPARATE instance — the normal API (SFTP,
//! Python, agents, every kernel config/security load) keeps reading the live
//! RAM store, never the older prefix (security review, 2026-11-27); a format
//! is refused while mounted; the device sees ZERO writes across status +
//! mount + reads + copy + off; a wrong key is refused; and the next boot is
//! degraded again (nothing persisted).
//!
//! A separate crate (not tests/kernel_unit_tests.rs, which also mounts fs.rs)
//! so the write counter is this crate's own mock.  The shims below are the
//! same stand-ins kernel_unit_tests.rs gives fs.rs (fixed provisioned key,
//! host ChaCha20 / SHA-256), not kernel logic.
#![cfg(not(target_os = "none"))]

extern crate alloc;

use std::sync::Mutex;

#[allow(dead_code)]
#[path = "../src/kernel/fs.rs"]
mod kernel_fs_real;

#[allow(dead_code)]
#[path = "../src/kernel/efs2_siv.rs"]
mod kernel_efs2_siv;

#[allow(dead_code)]
#[path = "../src/kernel/persistence_policy.rs"]
mod kernel_persistence_policy;

#[allow(dead_code)]
#[path = "../src/kernel/ota_doorbell_plan.rs"]
mod ota_doorbell_plan;

#[allow(dead_code)]
mod kernel {
    pub mod efs2_siv {
        pub use crate::kernel_efs2_siv::*;
    }
    pub mod persistence_policy {
        pub use crate::kernel_persistence_policy::*;
    }
    pub(crate) use crate::ota_doorbell_plan;

    /// Encryption ON, provisioned-hmac: keys are stable across the tests'
    /// simulated reboots (same stand-in as kernel_unit_tests.rs).
    pub mod branding {
        pub const FS_ENCRYPTION_ENABLED: bool = true;
        pub const FS_KEY_PERSISTENCE_STRATEGY: &str = "provisioned-hmac";
    }

    pub mod cpufeatures {
        pub fn enable_dit() {}
        pub fn disable_dit() {}
    }

    pub mod key_hierarchy {
        #[derive(Copy, Clone, PartialEq, Eq)]
        pub enum RootKeySource {
            Absent,
            Simulated,
            ProvisionedSeed,
        }
        pub fn root_key_source() -> RootKeySource {
            RootKeySource::ProvisionedSeed
        }
        pub fn derive_key_32(_label: &[u8]) -> [u8; 32] {
            [0xA5; 32]
        }
    }

    pub mod rng {
        use std::sync::atomic::{AtomicU64, Ordering};

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct RngError;
        impl RngError {
            pub fn as_str(self) -> &'static str {
                "rng: host test stub"
            }
        }

        pub fn try_getrandom(buf: &mut [u8]) -> Result<(), RngError> {
            static STATE: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
            for chunk in buf.chunks_mut(8) {
                let mut x = STATE.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
                x ^= x >> 12;
                x ^= x << 25;
                x ^= x >> 27;
                let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes();
                chunk.copy_from_slice(&v[..chunk.len()]);
            }
            Ok(())
        }

        /// RFC 8439 ChaCha20 block, `kernel::rng::chacha20_block` layout:
        /// consts | key(8) | counter_lo | counter_hi | nonce_lo | nonce_hi.
        pub fn chacha20_block(key: &[u32; 8], counter: u64, nonce: u64, out: &mut [u32; 16]) {
            fn qr(w: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
                w[a] = w[a].wrapping_add(w[b]);
                w[d] = (w[d] ^ w[a]).rotate_left(16);
                w[c] = w[c].wrapping_add(w[d]);
                w[b] = (w[b] ^ w[c]).rotate_left(12);
                w[a] = w[a].wrapping_add(w[b]);
                w[d] = (w[d] ^ w[a]).rotate_left(8);
                w[c] = w[c].wrapping_add(w[d]);
                w[b] = (w[b] ^ w[c]).rotate_left(7);
            }
            let mut w = [0u32; 16];
            w[..4].copy_from_slice(&[0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574]);
            w[4..12].copy_from_slice(key);
            w[12] = counter as u32;
            w[13] = (counter >> 32) as u32;
            w[14] = nonce as u32;
            w[15] = (nonce >> 32) as u32;
            let state = w;
            for _ in 0..10 {
                qr(&mut w, 0, 4, 8, 12);
                qr(&mut w, 1, 5, 9, 13);
                qr(&mut w, 2, 6, 10, 14);
                qr(&mut w, 3, 7, 11, 15);
                qr(&mut w, 0, 5, 10, 15);
                qr(&mut w, 1, 6, 11, 12);
                qr(&mut w, 2, 7, 8, 13);
                qr(&mut w, 3, 4, 9, 14);
            }
            for i in 0..16 {
                out[i] = w[i].wrapping_add(state[i]);
            }
        }
    }

    pub mod crypto {
        pub fn sha256(data: &[u8]) -> [u8; 32] {
            use sha2::{Digest, Sha256};
            Sha256::digest(data).into()
        }
        pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
            use hmac::{Hmac, Mac};
            let mut mac = Hmac::<sha2::Sha256>::new_from_slice(key).expect("hmac key");
            mac.update(message);
            mac.finalize().into_bytes().into()
        }
    }
}

#[allow(dead_code)]
mod drivers {
    /// Sparse virtio-blk stand-in that counts every write that reaches it.
    pub mod blk_virtio {
        use std::collections::BTreeMap;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Mutex;

        pub const SECTOR_SIZE: usize = 512;
        const SECTORS: usize = 300_000;

        static DISK: Mutex<Option<BTreeMap<usize, [u8; SECTOR_SIZE]>>> = Mutex::new(None);
        static WRITES: AtomicUsize = AtomicUsize::new(0);
        /// Sector that returns a read error (`usize::MAX`: none).
        static FAIL_READ: AtomicUsize = AtomicUsize::new(usize::MAX);
        pub fn test_fail_reads_of(block: Option<usize>) {
            FAIL_READ.store(block.unwrap_or(usize::MAX), Ordering::Release);
        }

        pub fn init() -> bool {
            let mut disk = DISK.lock().unwrap();
            if disk.is_none() {
                *disk = Some(BTreeMap::new());
            }
            true
        }
        pub fn capacity_sectors() -> Option<u64> {
            init().then_some(SECTORS as u64)
        }
        pub fn read_blocks(start: usize, out: &mut [u8]) -> Result<(), ()> {
            let disk = DISK.lock().unwrap();
            let disk = disk.as_ref().ok_or(())?;
            for (i, chunk) in out.chunks_mut(SECTOR_SIZE).enumerate() {
                if start + i >= SECTORS || start + i == FAIL_READ.load(Ordering::Acquire) {
                    return Err(());
                }
                match disk.get(&(start + i)) {
                    Some(b) => chunk.copy_from_slice(b),
                    None => chunk.fill(0),
                }
            }
            Ok(())
        }
        pub fn write_blocks(start: usize, data: &[u8]) -> Result<(), ()> {
            WRITES.fetch_add(1, Ordering::AcqRel);
            let mut disk = DISK.lock().unwrap();
            let disk = disk.as_mut().ok_or(())?;
            for (i, chunk) in data.chunks(SECTOR_SIZE).enumerate() {
                if start + i >= SECTORS {
                    return Err(());
                }
                let mut b = [0u8; SECTOR_SIZE];
                b.copy_from_slice(chunk);
                disk.insert(start + i, b);
            }
            Ok(())
        }
        pub fn test_wipe() {
            *DISK.lock().unwrap() = None;
        }
        pub fn test_writes() -> usize {
            WRITES.load(Ordering::Acquire)
        }
        pub fn test_snapshot() -> BTreeMap<usize, [u8; SECTOR_SIZE]> {
            DISK.lock().unwrap().clone().unwrap_or_default()
        }
        pub fn test_corrupt_block(block: usize) {
            if let Some(disk) = DISK.lock().unwrap().as_mut() {
                disk.entry(block).or_insert([0; SECTOR_SIZE])[0] ^= 0xFF;
            }
        }
    }

    /// Unused DWMMC stand-in (fs.rs names it under `cfg(test)`).
    pub mod blk_dwmmc {
        pub const SECTOR_SIZE: usize = 512;
        pub fn init() -> bool {
            false
        }
        pub fn real_capacity_sectors() -> Option<u64> {
            None
        }
        pub fn read_blocks(_start: usize, _out: &mut [u8]) -> Result<(), ()> {
            Err(())
        }
        pub fn write_blocks(_start: usize, _data: &[[u8; SECTOR_SIZE]]) -> Result<(), ()> {
            Err(())
        }
    }
}

use drivers::blk_virtio;
use kernel_fs_real as fsr;
use kernel_fs_real::salvage_rules as rules;

static LOCK: Mutex<()> = Mutex::new(());

fn ok<T>(r: Result<T, fsr::FsError>) -> T {
    r.unwrap_or_else(|e| panic!("fs error {}", e as u8))
}

fn mount_fresh() {
    blk_virtio::test_wipe();
    fsr::init();
    ok(fsr::select_storage_backend(
        fsr::StorageBackendKind::VirtioBlk,
    ));
}

fn reboot() {
    ok(fsr::select_storage_backend(
        fsr::StorageBackendKind::VirtioBlk,
    ));
}

/// Slot a write lands in next (`seq % log_records`).
fn next_slot() -> u32 {
    let (seq, recs) = fsr::test_log_position();
    (seq % u64::from(recs)) as u32
}

fn read_all(path: &str) -> Result<Vec<u8>, fsr::FsError> {
    let (_, size) = fsr::stat_path(path)?;
    let mut out = vec![0u8; size as usize];
    let mut off = 0;
    while off < out.len() {
        let n = fsr::read_file_chunk_path(path, off, &mut out[off..])?;
        assert!(n > 0);
        off += n;
    }
    Ok(out)
}

fn root_names() -> Vec<String> {
    let mut entries = vec![fsr::DirListEntry::empty(); 64];
    let n = ok(fsr::list_dir(fsr::ROOT_INODE, &mut entries));
    let mut v: Vec<String> = entries[..n]
        .iter()
        .map(|e| String::from_utf8(e.name[..e.name_len as usize].to_vec()).unwrap())
        .collect();
    v.sort();
    v
}

fn view_names(dir: &str) -> Vec<String> {
    let mut entries = vec![fsr::DirListEntry::empty(); 64];
    let (n, _) = ok(fsr::salvage_list_dir(dir, &mut entries));
    let mut v: Vec<String> = entries[..n]
        .iter()
        .map(|e| String::from_utf8(e.name[..e.name_len as usize].to_vec()).unwrap())
        .collect();
    v.sort();
    v
}

fn view_read(path: &str) -> Result<Vec<u8>, fsr::FsError> {
    let (_, size) = fsr::salvage_stat(path)?;
    let mut out = vec![0u8; size as usize];
    let mut off = 0;
    while off < out.len() {
        let n = fsr::salvage_read_chunk(path, off, &mut out[off..])?;
        assert!(n > 0);
        off += n;
    }
    Ok(out)
}

fn stage() -> &'static str {
    match fsr::mount_outcome() {
        fsr::MountOutcome::Degraded(f) => fsr::mount_stage_name(f.stage),
        _ => "not-degraded",
    }
}

/// Build a volume with a hole: `/keep/a.txt` + `/b.txt` inline, `/keep/big.bin`
/// in extents, then three later files; the slot of the first later file is
/// destroyed.  Returns the hole slot.
fn volume_with_a_hole() -> u32 {
    fsr::test_set_log_sectors_override(256); // 32 slots
    mount_fresh();
    ok(fsr::create_dir_path("/keep"));
    ok(fsr::create_file_path("/keep/a.txt", b"alpha"));
    ok(fsr::create_file_path("/keep/big.bin", &vec![0x5Au8; 9000]));
    ok(fsr::create_file_path("/b.txt", b"bravo"));
    // A security-config file whose prefix version is OLDER than the live
    // one (the security review's rollback case).
    ok(fsr::create_dir_path("/etc"));
    ok(fsr::create_file_path("/etc/sec.conf", b"old-volume-config"));
    let hole = next_slot();
    ok(fsr::create_file_path("/late1.txt", b"one"));
    ok(fsr::create_file_path("/late2.txt", b"two"));
    ok(fsr::create_file_path("/late3.txt", b"three"));
    let (base, _) = fsr::virtio_region().unwrap();
    // Log slot `hole`, first sector (base + superblock 8 + slot * 8).
    blk_virtio::test_corrupt_block((base + 8 + u64::from(hole) * 8) as usize);
    hole
}

#[test]
fn hole_degrades_and_salvage_reads_exactly_the_prefix_without_writing() {
    let _g = LOCK.lock().unwrap();
    let hole = volume_with_a_hole();
    reboot();
    assert_eq!(stage(), "log-replay", "a hole must degrade at log-replay");
    assert!(fsr::persistence_degraded().is_some());
    // The degraded RAM store takes a file the operator made this session,
    // and holds the LIVE security config.
    ok(fsr::upsert_file_path("/ram_session.txt", b"ram"));
    ok(fsr::create_dir_path("/etc"));
    ok(fsr::upsert_file_path("/etc/sec.conf", b"live-config"));

    let disk_before = blk_virtio::test_snapshot();
    let writes_before = blk_virtio::test_writes();

    // status: counts only, nothing mounted.
    let r = fsr::salvage_status().unwrap_or_else(|e| panic!("{}", e.text()));
    assert_eq!(fsr::mount_stage_name(r.stage), "log-replay");
    assert_eq!(r.scan.log_records, 32);
    assert_eq!(r.scan.prefix, hole);
    assert_eq!(r.scan.hole_at, Some((hole, rules::HoleKind::Integrity)));
    assert_eq!(r.scan.unreadable_after, 0);
    assert_eq!(
        r.scan.after_hole, 2,
        "late2 + late3 are intact after the hole"
    );
    assert_eq!(r.tree.dirs, 2);
    assert_eq!(r.tree.files, 4);
    assert_eq!(r.tree.inline_files, 3);
    assert_eq!(r.tree.extent_files, 1);
    assert!(!fsr::salvage_mounted());
    assert_eq!(
        root_names(),
        ["etc", "ram_session.txt"],
        "status must not mount"
    );

    // mount CONFIRM: a SEPARATE view holding exactly the prefix's tree.
    let m = fsr::salvage_mount().unwrap_or_else(|e| panic!("{}", e.text()));
    assert_eq!(m.scan, r.scan);
    assert!(fsr::salvage_mounted());
    assert_eq!(view_names("/"), ["b.txt", "etc", "keep"]);
    let mut one = vec![fsr::DirListEntry::empty(); 1];
    assert_eq!(
        ok(fsr::salvage_list_dir("/", &mut one)),
        (1, 3),
        "m-1: the total is known when the buffer is short"
    );
    assert_eq!(ok(view_read("/keep/a.txt")), b"alpha");
    assert_eq!(ok(view_read("/b.txt")), b"bravo");
    for gone in ["/late1.txt", "/late2.txt", "/late3.txt", "/ram_session.txt"] {
        assert!(
            matches!(fsr::salvage_stat(gone), Err(fsr::FsError::NotFound)),
            "{gone} in the view"
        );
    }
    // Extent bytes have no integrity tag: an error, never zeros or garbage.
    let mut buf = [0u8; 64];
    assert!(matches!(
        fsr::salvage_read_chunk("/keep/big.bin", 0, &mut buf),
        Err(fsr::FsError::Corrupted)
    ));
    assert!(buf.iter().all(|&b| b == 0), "no byte handed out");
    let (_, big) = ok(fsr::salvage_stat("/keep/big.bin"));
    assert_eq!(big, 9000, "metadata still shows what the prefix says");

    // Security review (2026-11-27): every OTHER reader — the normal API that
    // SFTP, Python, agent tools and every kernel config/security load use —
    // still sees the live RAM store, never the view.  A "config reload" now
    // reads the live config, not the older prefix.
    assert_eq!(ok(read_all("/etc/sec.conf")), b"live-config");
    assert_eq!(root_names(), ["etc", "ram_session.txt"]);
    for view_only in ["/b.txt", "/keep/a.txt", "/keep"] {
        assert!(
            ok(fsr::resolve_path(view_only)).is_none(),
            "{view_only} leaked"
        );
    }
    let mut b2 = [0u8; 16];
    assert!(matches!(
        fsr::read_file_chunk_path("/b.txt", 0, &mut b2),
        Err(fsr::FsError::NotFound)
    ));
    // The view itself holds the older one (read only through salvage_*).
    assert_eq!(ok(view_read("/etc/sec.conf")), b"old-volume-config");

    // Storage stays OFF: every degraded gate keeps reading Degraded.
    assert!(fsr::persistence_degraded().is_some());
    assert_eq!(
        fsr::persist_state(),
        kernel_persistence_policy::PersistState::Degraded
    );
    // Refused while mounted: a format, a second mount.
    assert!(fsr::format_volume().is_err());
    assert!(matches!(
        fsr::salvage_mount(),
        Err(fsr::SalvageRefusal::State(_))
    ));
    // Writes (kernel or the explicit `fs salvage copy`) go to the RAM store,
    // never into the view, never to the device.
    let copied = ok(view_read("/keep/a.txt"));
    ok(fsr::upsert_file_path("/ram_copy.txt", &copied));
    assert_eq!(ok(read_all("/ram_copy.txt")), b"alpha");
    assert!(matches!(
        fsr::salvage_stat("/ram_copy.txt"),
        Err(fsr::FsError::NotFound)
    ));
    // status works while mounted, same answer.
    assert_eq!(fsr::salvage_status().ok().map(|s| s.scan), Some(r.scan));

    // off: the view is gone; the RAM store never moved.
    assert!(fsr::salvage_off().is_ok());
    assert!(!fsr::salvage_mounted());
    assert!(fsr::salvage_stat("/b.txt").is_err());
    assert_eq!(root_names(), ["etc", "ram_copy.txt", "ram_session.txt"]);
    assert_eq!(stage(), "log-replay");
    assert!(matches!(
        fsr::salvage_off(),
        Err(fsr::SalvageRefusal::State(_))
    ));

    assert_eq!(
        blk_virtio::test_writes(),
        writes_before,
        "status + mount + reads + off wrote to the device"
    );
    assert_eq!(blk_virtio::test_snapshot(), disk_before);

    // Never across reboot: the next boot degrades again, nothing mounted
    // (a backend switch drops a mounted view).
    assert!(fsr::salvage_mount().is_ok());
    reboot();
    assert_eq!(stage(), "log-replay");
    assert!(!fsr::salvage_mounted());
    assert_eq!(blk_virtio::test_writes(), writes_before, "the boot wrote");
    fsr::test_set_log_sectors_override(0);
}

#[test]
fn salvage_refuses_a_volume_under_another_key_and_a_healthy_boot() {
    let _g = LOCK.lock().unwrap();
    fsr::test_set_log_sectors_override(256);
    mount_fresh();
    ok(fsr::create_file_path("/a.txt", b"alpha"));
    // Healthy: nothing to salvage.
    assert!(matches!(
        fsr::salvage_status(),
        Err(fsr::SalvageRefusal::NotDegraded)
    ));
    assert!(matches!(
        fsr::salvage_mount(),
        Err(fsr::SalvageRefusal::NotDegraded)
    ));
    // Another key (re-provisioned image): foreign-or-rekeyed, refused.
    fsr::test_rekey(0x3C);
    reboot();
    assert_eq!(stage(), "foreign-or-rekeyed");
    let writes = blk_virtio::test_writes();
    for r in [fsr::salvage_status().err(), fsr::salvage_mount().err()] {
        match r {
            Some(fsr::SalvageRefusal::Stage(why)) => {
                assert!(why.contains("another key"), "{why}")
            }
            _ => panic!("a wrong key must be refused, never guessed at"),
        }
    }
    assert!(!fsr::salvage_mounted());
    assert_eq!(blk_virtio::test_writes(), writes);
    fsr::init(); // the shim's key again
    fsr::test_set_log_sectors_override(0);
}

// ── The pure leaf ───────────────────────────────────────────────────────────

#[test]
fn scan_splits_at_the_first_hole_and_counts_what_follows() {
    use rules::{HoleKind, Slot};
    let r = Slot::Record;
    let n = Slot::NotRecord;
    let u = Slot::Unreadable;
    let slots = [r, r, n, r, u, n, r, r];
    let s = rules::scan_log(8, |i| slots[i as usize]);
    assert_eq!(
        (s.prefix, s.hole_at, s.after_hole, s.unreadable_after),
        (2, Some((2, HoleKind::Integrity)), 3, 1)
    );
    assert_eq!(rules::scan_log(4, |_| r).hole_at, None);
    assert_eq!(rules::scan_log(4, |_| n).prefix, 0);
    // I-1: an unreadable slot ends the prefix, reported as such.
    let s = rules::scan_log(4, |i| if i == 1 { u } else { r });
    assert_eq!(
        (s.prefix, s.hole_at, s.after_hole),
        (1, Some((1, HoleKind::Unreadable)), 2)
    );
}

/// H-1 (fix round 1): system and secret trees are never read out, by a
/// fixed rule (component-wise; canonical paths).
#[test]
fn secret_and_system_trees_are_never_read_out() {
    for p in [
        "/etc",
        "/etc/agentic/users.db",
        "/etc/ssh_authkeys.bin",
        "/etc/agentic/fs_acl.conf",
        "/etc/agentic/cert_bundle.bin",
        "/ota/state.bin",
        "/var/lib/time.floor",
        "/var/log/audit.chain",
        "/var/log/console.log",
        "/var/ai-memory.enc",
    ] {
        assert!(rules::read_forbidden(p), "{p}");
    }
    for p in [
        "/var/notes.txt",
        "/rec/case1",
        "/sandbox/a",
        "/etcetera/x",
        "/var/logbook.txt",
        "/",
    ] {
        assert!(!rules::read_forbidden(p), "{p}");
    }
}

/// m-3 / m-6 (fix round 1).
#[test]
fn copies_are_marked_and_control_bytes_are_escaped() {
    assert_eq!(
        rules::salvaged_name("/sandbox/a.txt"),
        "/sandbox/a.txt.SALVAGED"
    );
    assert_eq!(
        rules::salvaged_name("/sandbox/a.SALVAGED"),
        "/sandbox/a.SALVAGED"
    );
    assert_eq!(
        rules::escape_for_terminal(b"ok\x1b[2J\tz\x7f\nend\xc2\x9b\xc3\xa9"),
        b"ok\\x1B[2J\tz\\x7F\r\nend\\xC2\\x9B\xc3\xa9".to_vec()
    );
}

#[test]
fn only_a_verified_bound_volume_is_salvageable() {
    use rules::{eligibility, Eligibility, StageClass};
    assert_eq!(
        eligibility(StageClass::ReplayRejected),
        Eligibility::Allowed
    );
    assert_eq!(
        eligibility(StageClass::ReplayedThenFailed),
        Eligibility::Allowed
    );
    for c in [
        StageClass::NoTrustedSuperblock,
        StageClass::ForeignOrNewer,
        StageClass::Unbound,
        StageClass::NoMedium,
    ] {
        assert!(matches!(eligibility(c), Eligibility::Refused(_)), "{c:?}");
    }
}

#[test]
fn verbs_state_rule_and_audit_packing() {
    use rules::{parse_verb, transition, Verb};
    assert_eq!(parse_verb(b"status"), Verb::Status);
    assert_eq!(parse_verb(b"  mount   CONFIRM "), Verb::Mount);
    assert_eq!(parse_verb(b"mount"), Verb::MountUnconfirmed);
    assert_eq!(parse_verb(b"mount confirm"), Verb::MountUnconfirmed);
    assert_eq!(parse_verb(b"off"), Verb::Off);
    assert_eq!(parse_verb(b""), Verb::Usage);
    assert_eq!(parse_verb(b"status now"), Verb::Usage);
    assert_eq!(parse_verb(b"ls"), Verb::Ls(b"/"));
    assert_eq!(parse_verb(b"ls /keep"), Verb::Ls(b"/keep"));
    assert_eq!(parse_verb(b"cat /b.txt"), Verb::Cat(b"/b.txt"));
    assert_eq!(parse_verb(b"cat"), Verb::Usage);
    assert_eq!(
        parse_verb(b"copy /a /sandbox/a"),
        Verb::Copy(b"/a", b"/sandbox/a")
    );
    assert_eq!(parse_verb(b"copy /a"), Verb::Usage);
    assert!(transition(false, Verb::Cat(b"/a")).is_err());
    assert!(transition(false, Verb::Ls(b"/")).is_err());
    assert!(transition(true, Verb::Copy(b"/a", b"/b")).is_ok());
    assert!(transition(true, Verb::Mount).is_err());
    assert!(transition(false, Verb::Off).is_err());
    assert!(transition(false, Verb::Mount).is_ok());
    assert!(transition(true, Verb::Status).is_ok());
    assert_eq!(rules::pack_audit(4, 3, 2), (4 << 24) | (3 << 12) | 2);
    assert_eq!(rules::pack_audit(4, 1 << 20, 0), (4 << 24) | (0xFFF << 12));
    let line = rules::status_line(
        "log-replay",
        &rules::LogScan {
            log_records: 32,
            prefix: 5,
            hole_at: Some((5, rules::HoleKind::Integrity)),
            after_hole: 2,
            unreadable_after: 0,
        },
        Some(&rules::TreeCounts {
            dirs: 1,
            files: 3,
            inline_files: 2,
            extent_files: 1,
        }),
    );
    assert_eq!(
        line,
        "fs salvage: stage=log-replay log_slots=32 prefix_records=5 first_hole_slot=5 (integrity) valid_after_hole=2 unreadable_after_hole=0 (counted, NOT merged) dirs=1 files=3 (inline readable=2 extent refused=1)"
    );
}

/// I-1 (fix round 1): an UNREADABLE slot (EIO, the likely SD failure)
/// fails the normal mount as before, but in salvage it ends the prefix like
/// an integrity hole and is reported as `unreadable`; the prefix reads back.
#[test]
fn an_unreadable_slot_ends_the_prefix_instead_of_blocking_salvage() {
    let _g = LOCK.lock().unwrap();
    fsr::test_set_log_sectors_override(256);
    mount_fresh();
    ok(fsr::create_file_path("/a.txt", b"alpha"));
    ok(fsr::create_file_path("/b.txt", b"bravo"));
    let bad = next_slot();
    ok(fsr::create_file_path("/c.txt", b"charlie"));
    ok(fsr::create_file_path("/d.txt", b"delta"));
    let (base, _) = fsr::virtio_region().unwrap();
    blk_virtio::test_fail_reads_of(Some((base + 8 + u64::from(bad) * 8) as usize));
    reboot();
    assert_eq!(
        stage(),
        "log-replay",
        "the normal mount still refuses an EIO slot"
    );
    let writes = blk_virtio::test_writes();
    let r = fsr::salvage_status().unwrap_or_else(|e| panic!("{}", e.text()));
    assert_eq!(r.scan.prefix, bad);
    assert_eq!(r.scan.hole_at, Some((bad, rules::HoleKind::Unreadable)));
    assert_eq!(r.scan.after_hole, 1, "d.txt");
    assert!(fsr::salvage_mount().is_ok());
    assert_eq!(ok(view_read("/b.txt")), b"bravo");
    assert!(fsr::salvage_stat("/c.txt").is_err());
    assert!(fsr::salvage_off().is_ok());
    assert_eq!(blk_virtio::test_writes(), writes);
    blk_virtio::test_fail_reads_of(None);
    fsr::test_set_log_sectors_override(0);
}

/// Fix round 2 (automated security review): invalid UTF-8 is escaped byte
/// by byte, decoded C1 is escaped, valid text passes.
#[test]
fn terminal_escape_validates_utf8() {
    let e = |b: &[u8]| rules::escape_for_terminal(b);
    assert_eq!(e(b"\x9b[2J"), b"\\x9B[2J".to_vec(), "raw 8-bit CSI");
    assert_eq!(e(b"a\x80b"), b"a\\x80b".to_vec(), "lone continuation byte");
    assert_eq!(e(b"\xc0\xaf"), b"\\xC0\\xAF".to_vec(), "overlong '/'");
    assert_eq!(e(b"x\xe6\x97"), b"x\\xE6\\x97".to_vec(), "truncated tail");
    assert_eq!(e(b"\xc2\x85"), b"\\xC2\\x85".to_vec(), "decoded C1 (NEL)");
    let ok = "Größe 日本語 é\tz";
    assert_eq!(
        e(ok.as_bytes()),
        ok.as_bytes().to_vec(),
        "valid text unchanged"
    );
}

/// Fix round 2: lines that run or wrap `fs salvage` are recognised for
/// history exclusion and wrapper/pipeline refusal.
#[test]
fn salvage_lines_are_recognised_anywhere() {
    for l in [
        &b"fs salvage cat /var/a"[..],
        b"  FS\tSalvage ls",
        b"fs salvage cat /x|grep .",
        b"watch fs salvage cat /x",
        b"nexusos-agent shell fs salvage ls /var",
        b"status;fs salvage ls",
        b"fs salvag /var/a",
        b"fs SALVge x",
        b"write /agent-chat.py \"fs salvage cat /var/a\"",
    ] {
        assert!(rules::mentions_salvage(l), "{}", String::from_utf8_lossy(l));
    }
    for l in [
        &b"fs"[..],
        b"fs acl list",
        b"cat /var/salvage_notes.txt",
        b"write /var/fs salvaged",
        b"rec salvage x",
    ] {
        assert!(
            !rules::mentions_salvage(l),
            "{}",
            String::from_utf8_lossy(l)
        );
    }
}

/// Fix round 3: the verb runs only as a line typed directly — never under
/// an active output capture (pipeline, SSH exec, agent bridge) nor nested
/// under another command (`script run`, `watch`, shims).
#[test]
fn the_verb_runs_only_typed_directly() {
    assert!(rules::direct_run(false, 1).is_ok());
    assert_eq!(
        rules::direct_run(true, 1),
        Err(rules::WRAPPED_REFUSAL),
        "capture"
    );
    assert!(
        rules::direct_run(false, 2).is_err(),
        "script / watch / shim"
    );
    assert!(
        rules::direct_run(false, 0).is_err(),
        "not from the dispatcher"
    );
    assert!(!rules::WRAPPED_REFUSAL.contains('/'), "no path in the text");
}

// ─── `fs check` / `fs repair` (2026-12-18, src/kernel/efs2_check.rs) ───────

use kernel_fs_real::check_rules as chk;

fn slot_lba(slot: u32) -> usize {
    let (base, _) = fsr::virtio_region().unwrap();
    (base + 8 + u64::from(slot) * 8) as usize
}

/// A mounted volume with inline files, one extent file and a directory.
fn small_volume() {
    fsr::test_set_log_sectors_override(256); // 32 slots
    mount_fresh();
    ok(fsr::create_dir_path("/keep"));
    ok(fsr::create_file_path("/keep/a.txt", b"alpha"));
    ok(fsr::create_file_path("/keep/big.bin", &vec![0x5Au8; 9000]));
    ok(fsr::create_file_path("/b.txt", b"bravo"));
    ok(fsr::create_file_path("/c.txt", b"charlie"));
}

fn mounted(r: &chk::Report) -> (chk::Superblock, chk::LogHealth, chk::TreeFindings) {
    match r {
        chk::Report::Mounted {
            superblock,
            log,
            tree,
            ..
        } => (*superblock, *log, *tree),
        other => panic!("not a mounted report: {other:?}"),
    }
}

fn files_intact() {
    assert_eq!(ok(read_all("/keep/a.txt")), b"alpha");
    assert_eq!(ok(read_all("/b.txt")), b"bravo");
    assert_eq!(ok(read_all("/c.txt")), b"charlie");
    assert_eq!(ok(read_all("/keep/big.bin")), vec![0x5Au8; 9000]);
}

#[test]
fn check_of_a_sound_volume_is_clean_and_writes_nothing() {
    let _g = LOCK.lock().unwrap();
    small_volume();
    let writes = blk_virtio::test_writes();
    let r = ok(fsr::check(true));
    let (sb, log, tree) = mounted(&r);
    assert_eq!(sb, chk::Superblock::Sound);
    assert_eq!((log.expected, log.records, log.damaged()), (5, 5, 0));
    assert_eq!(tree, chk::TreeFindings::default());
    assert_eq!(r.verdict(), chk::Verdict::Clean);
    match r {
        chk::Report::Mounted { data: Some(d), .. } => {
            assert_eq!((d.files, d.unreadable_units), (1, 0));
            assert!(d.units >= 1);
        }
        _ => panic!("data scan missing"),
    }
    // A repair of a clean volume does nothing at all.
    let (done, after) = fsr::repair().unwrap_or_else(|e| panic!("{}", e.text()));
    assert_eq!(done, chk::RepairDone::default());
    assert_eq!(after.verdict(), chk::Verdict::Clean);
    assert_eq!(
        blk_virtio::test_writes(),
        writes,
        "scan + no-op repair wrote"
    );
}

/// THE case the scanner exists for: a committed record goes bad while the
/// volume is mounted.  Unrepaired, the next boot degrades; repaired, it
/// mounts with every file.
#[test]
fn a_lost_log_record_is_found_and_rewritten_from_the_live_state() {
    let _g = LOCK.lock().unwrap();
    small_volume();
    blk_virtio::test_corrupt_block(slot_lba(1));
    let r = ok(fsr::check(false));
    let (_, log, _) = mounted(&r);
    assert_eq!((log.lost, log.unreadable, log.first_bad), (1, 0, Some(1)));
    assert_eq!(r.verdict(), chk::Verdict::Repairable);
    assert_eq!(chk::repair_plan(&r), chk::RepairPlan::Rewrite);

    let generation = fsr::test_generation();
    let (done, after) = fsr::repair().unwrap_or_else(|e| panic!("{}", e.text()));
    assert_eq!(done.records_written, 5, "every live entry written again");
    assert_eq!(after.verdict(), chk::Verdict::Clean);
    assert_eq!(fsr::test_generation(), generation.wrapping_add(1));
    let (seq, recs) = fsr::test_log_position();
    assert_eq!(
        seq % u64::from(recs),
        5,
        "the new generation starts at slot 0"
    );
    files_intact();

    reboot();
    assert_eq!(stage(), "not-degraded", "the repaired volume must mount");
    assert!(matches!(fsr::mount_outcome(), fsr::MountOutcome::Mounted));
    files_intact();
    // And it keeps working as a normal volume.
    ok(fsr::create_file_path("/after.txt", b"after"));
    reboot();
    assert_eq!(ok(read_all("/after.txt")), b"after");
}

/// The control: the same damage WITHOUT the repair is a degraded boot.
#[test]
fn the_same_damage_unrepaired_degrades_the_next_boot() {
    let _g = LOCK.lock().unwrap();
    small_volume();
    blk_virtio::test_corrupt_block(slot_lba(1));
    reboot();
    assert_eq!(stage(), "log-replay");
    // On the degraded boot the scanner reads the untouched volume and the
    // repair refuses.
    let writes = blk_virtio::test_writes();
    match ok(fsr::check(false)) {
        chk::Report::Degraded(d) => {
            assert_eq!(d.stage, "log-replay");
            assert!(!d.was_read_failure);
            assert_eq!(d.now, None, "the superblock itself verifies");
            assert_eq!(d.log, Some((1, 3, 0)));
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(
        fsr::repair(),
        Err(fsr::RepairRefusal::Plan(chk::REFUSE_DEGRADED))
    ));
    assert_eq!(
        blk_virtio::test_writes(),
        writes,
        "a degraded volume was written"
    );
}

#[test]
fn an_unreadable_slot_is_counted_and_a_medium_that_keeps_failing_is_said_so() {
    let _g = LOCK.lock().unwrap();
    small_volume();
    blk_virtio::test_fail_reads_of(Some(slot_lba(2)));
    let r = ok(fsr::check(false));
    let (_, log, _) = mounted(&r);
    assert_eq!((log.lost, log.unreadable, log.first_bad), (0, 1, Some(2)));
    // The mock keeps refusing the sector after the rewrite: the scan after
    // the repair must say the findings are still there.
    let (done, after) = fsr::repair().unwrap_or_else(|e| panic!("{}", e.text()));
    assert_eq!(done.records_written, 5);
    assert_eq!(after.verdict(), chk::Verdict::Repairable);
    assert!(chk::repair_lines(&done, &after)[1].contains("STILL has findings"));
    blk_virtio::test_fail_reads_of(None);
    assert_eq!(ok(fsr::check(false)).verdict(), chk::Verdict::Clean);
}

#[test]
fn table_damage_is_corrected_without_deleting_anything() {
    let _g = LOCK.lock().unwrap();
    small_volume();
    fsr::test_damage_tables(0, "/b.txt", ""); // wrong link count
    fsr::test_damage_tables(1, "/c.txt", ""); // no name left
    fsr::test_damage_tables(2, "/", ""); // an entry that names nothing
    fsr::test_damage_tables(3, "/", ""); // free run listed twice
    let r = ok(fsr::check(false));
    let (_, _, tree) = mounted(&r);
    assert_eq!(
        (
            tree.link_mismatch,
            tree.orphans,
            tree.dangling,
            tree.free_mismatch
        ),
        (1, 1, 1, true)
    );
    assert_eq!(tree.blocking(), 0);
    assert_eq!(r.verdict(), chk::Verdict::Repairable);

    let (done, after) = fsr::repair().unwrap_or_else(|e| panic!("{}", e.text()));
    assert_eq!(
        (
            done.names_dropped,
            done.attached,
            done.links_fixed,
            done.free_rebuilt
        ),
        (1, 1, 1, true)
    );
    assert_eq!(after.verdict(), chk::Verdict::Clean);
    reboot();
    assert_eq!(stage(), "not-degraded");
    assert_eq!(ok(read_all("/b.txt")), b"bravo");
    assert_eq!(ok(read_all("/keep/big.bin")), vec![0x5Au8; 9000]);
    // The nameless file kept its bytes under an id-only name.
    let mut entries = vec![fsr::DirListEntry::empty(); 8];
    let lf = ok(fsr::resolve_path("/lost+found")).expect("lost+found");
    let n = ok(fsr::list_dir(lf, &mut entries));
    assert_eq!(n, 1);
    let name = String::from_utf8(entries[0].name[..entries[0].name_len as usize].to_vec()).unwrap();
    assert!(name.starts_with("inode."), "{name}");
    assert_eq!(ok(read_all(&format!("/lost+found/{name}"))), b"charlie");
    assert!(matches!(
        fsr::stat_path("/ghost"),
        Err(fsr::FsError::NotFound)
    ));
}

#[test]
fn two_files_on_the_same_sectors_are_never_decided_by_a_repair() {
    let _g = LOCK.lock().unwrap();
    small_volume();
    ok(fsr::create_file_path("/big2.bin", &vec![0x33u8; 9000]));
    fsr::test_damage_tables(4, "/big2.bin", "/keep/big.bin");
    let writes = blk_virtio::test_writes();
    let r = ok(fsr::check(false));
    let (_, _, tree) = mounted(&r);
    assert_eq!(tree.extent_overlaps, 1);
    assert_eq!(r.verdict(), chk::Verdict::NeedsOperator);
    assert!(matches!(
        fsr::repair(),
        Err(fsr::RepairRefusal::Plan(chk::REFUSE_BLOCKING))
    ));
    assert_eq!(blk_virtio::test_writes(), writes, "a refused repair wrote");
}

/// Orange Pi 5 Plus, 2026-12-18: the superblock could not be READ at boot.
/// The scanner tells a medium that still fails from one that reads again
/// (restart, do not format), and never writes.
#[test]
fn a_superblock_read_failure_is_told_apart_from_a_bad_volume() {
    let _g = LOCK.lock().unwrap();
    small_volume();
    let (base, _) = fsr::virtio_region().unwrap();
    blk_virtio::test_fail_reads_of(Some(base as usize));
    reboot();
    assert_eq!(stage(), "superblock-read");
    let writes = blk_virtio::test_writes();
    match ok(fsr::check(false)) {
        chk::Report::Degraded(d) => {
            assert!(d.was_read_failure);
            assert_eq!(d.now, Some("superblock-read"));
        }
        other => panic!("{other:?}"),
    }
    blk_virtio::test_fail_reads_of(None);
    let r = ok(fsr::check(false));
    match r {
        chk::Report::Degraded(d) => {
            assert_eq!(d.now, None);
            assert_eq!(d.log, Some((5, 0, 0)));
        }
        other => panic!("{other:?}"),
    }
    let lines = chk::report_lines(&r).join("\n");
    assert!(
        lines.contains("restart to mount it (do NOT format)"),
        "{lines}"
    );
    assert!(fsr::repair().is_err());
    assert_eq!(blk_virtio::test_writes(), writes);
    reboot();
    assert_eq!(stage(), "not-degraded");
    files_intact();
}

#[test]
fn unreadable_file_data_is_reported_and_called_uncorrectable() {
    let _g = LOCK.lock().unwrap();
    small_volume();
    let lba = fsr::test_first_extent_lba("/keep/big.bin").expect("extent file");
    blk_virtio::test_fail_reads_of(Some(lba as usize));
    let r = ok(fsr::check(true));
    blk_virtio::test_fail_reads_of(None);
    match r {
        chk::Report::Mounted { data: Some(d), .. } => {
            assert_eq!((d.unreadable_units, d.files_affected), (1, 1));
            assert!(d.first_inode.is_some());
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(r.verdict(), chk::Verdict::NeedsOperator);
    // The metadata is sound, so there is nothing for a repair to write.
    assert_eq!(chk::repair_plan(&r), chk::RepairPlan::Nothing);
    let lines = chk::report_lines(&r).join("\n");
    assert!(lines.contains("readability only"), "{lines}");
    assert!(lines.contains("cannot be corrected"), "{lines}");
}

#[test]
fn check_rules_names_log_count_verbs_and_console_gate() {
    let n = |used, dir, links| chk::Node { used, dir, links };
    // 0 root, 1 dir, 2 file with two names but links=1, 3 nameless file,
    // 4 unused.
    let nodes = [
        n(true, true, 1),
        n(true, true, 1),
        n(true, false, 1),
        n(true, false, 1),
        n(false, false, 0),
    ];
    let names = [
        chk::Name {
            parent: 0,
            child: 1,
        },
        chk::Name {
            parent: 0,
            child: 2,
        },
        chk::Name {
            parent: 1,
            child: 2,
        },
        chk::Name {
            parent: 0,
            child: 4,
        }, // dangling
        chk::Name {
            parent: 2,
            child: 1,
        }, // under a file
        chk::Name {
            parent: 0,
            child: 9,
        }, // out of range
    ];
    let t = chk::check_names(&nodes, &names, 0);
    assert_eq!(
        (
            t.dangling,
            t.bad_parent,
            t.orphans,
            t.link_mismatch,
            t.root_bad
        ),
        (2, 1, 1, 1, false)
    );
    assert!(chk::check_names(&nodes[1..], &[], 0).root_bad == false);
    assert!(chk::check_names(&[n(true, false, 1)], &[], 0).root_bad);

    let mut ex = [(256, 128), (0, 128), (128, 256), (512, 100), (1024, 128)];
    assert_eq!(chk::check_extents(&mut ex, 1024, 128), (2, 1));

    assert_eq!(chk::committed_records(0, 32, false), 0);
    assert_eq!(chk::committed_records(37, 32, false), 5);
    assert_eq!(chk::committed_records(64, 32, true), 32);
    assert_eq!(chk::committed_records(64, 32, false), 0);
    assert_eq!(chk::committed_records(5, 0, true), 0);

    assert_eq!(
        chk::parse_verb(b"check", b""),
        chk::Verb::Check { data: false }
    );
    assert_eq!(
        chk::parse_verb(b"check", b" data "),
        chk::Verb::Check { data: true }
    );
    assert_eq!(chk::parse_verb(b"check", b"all"), chk::Verb::Usage);
    assert_eq!(
        chk::parse_verb(b"repair", b""),
        chk::Verb::RepairUnconfirmed
    );
    assert_eq!(chk::parse_verb(b"repair", b"confirm"), chk::Verb::Usage);
    assert_eq!(chk::parse_verb(b"repair", b"CONFIRM"), chk::Verb::Repair);

    assert!(chk::repair_may_run(true, false));
    assert!(!chk::repair_may_run(false, false), "never over SSH");
    assert!(!chk::repair_may_run(true, true), "never for the agent");
    assert_eq!(chk::pack_audit(2, 5000, 3), (2 << 24) | (0xFFF << 12) | 3);
}
