//! The queue between the audit ring and its file (2026-12-24, UCF LOG-003,
//! HIPAA 164.312(b)): the real `audit.rs`, `refusals.rs` and `refusal_svc.rs`
//! over an in-memory file system.  A crate of its own because it fills the
//! global ring, which the other tests of `real_modules.rs` need half empty.
#![cfg(not(target_os = "none"))]
#![allow(dead_code)]

extern crate alloc;

#[path = "."]
mod kernel {
    #[path = "../src/kernel/audit.rs"]
    pub mod audit;
    #[path = "../src/kernel/audit_record.rs"]
    pub mod audit_record;
    #[path = "support/fs_mem.rs"]
    pub mod fs;
    #[path = "../src/kernel/persistence_policy.rs"]
    pub mod persistence_policy;
    #[path = "../src/kernel/refusal_svc.rs"]
    pub mod refusal_svc;
    #[path = "../src/kernel/refusals.rs"]
    pub mod refusals;

    pub mod crypto {
        pub fn sha256(data: &[u8]) -> [u8; 32] {
            use sha2::Digest;
            sha2::Sha256::digest(data).into()
        }
    }
    pub mod interaction_svc {
        pub fn mirror_audit(_: u8, _: u32, _: &str, _: u8, _: u32) {}
    }
    pub mod logging {
        pub enum LogOutcome {
            Success,
            Failure,
        }
        pub fn log_security(_: u64, _: &str, _: &str, _: &str, _: LogOutcome, _: &str) {}
    }
    pub mod sandbox {
        pub fn current_script() -> u32 {
            52
        }
    }
    pub mod wallclock {
        use std::sync::atomic::{AtomicU64, Ordering};
        pub static NOW_MS: AtomicU64 = AtomicU64::new(0);
        pub fn monotonic_ms() -> u64 {
            NOW_MS.load(Ordering::Relaxed)
        }
        pub fn audit_stamp() -> u64 {
            0
        }
    }
}

use kernel::audit::{self, AuditAction, AuditResult};
use kernel::{fs, refusal_svc, wallclock::NOW_MS};
use std::sync::atomic::Ordering;
use std::sync::MutexGuard;

const CHAIN: &str = "/var/log/audit.chain";
const PREV: &str = "/var/log/audit.chain.prev";

/// One row of the file.
#[derive(Debug, PartialEq)]
struct Row {
    action: u8,
    result: u8,
    hash: u32,
    name: String,
}

fn split(file: &str) -> Vec<Vec<u8>> {
    let (chain, mut out, mut at) = (fs::get(file).unwrap_or_default(), Vec::new(), 0);
    while at < chain.len() {
        let n = usize::from(u16::from_le_bytes([chain[at], chain[at + 1]]));
        out.push(chain[at + 2..at + 2 + n].to_vec());
        at += 2 + n;
    }
    out
}

/// Both files: the older one is what the rotation left.
fn records() -> Vec<Vec<u8>> {
    let mut all = split(PREV);
    all.extend(split(CHAIN));
    all
}

fn put(records: &[Vec<u8>]) {
    let mut all = Vec::new();
    for r in records {
        all.extend_from_slice(&u16::try_from(r.len()).unwrap().to_le_bytes());
        all.extend_from_slice(r);
    }
    fs::put(CHAIN, &all);
}

/// The rows, by the layout `AuditEntry::serialize_for_chain` writes.
fn rows() -> Vec<Row> {
    let mut probe = [0u8; audit::MAX_AUDIT_ENTRY_BYTES];
    let len = audit::AuditEntry {
        timestamp: 1,
        user_id: 0,
        action: AuditAction::DataRead,
        resource: "NAME",
        result: AuditResult::Success,
        data_hash: 0,
        prev_entry_hash: [0; 32],
    }
    .serialize_for_chain(0, &mut probe);
    let name_at = probe[..len].windows(4).position(|w| w == b"NAME").unwrap();
    records()
        .iter()
        .map(|r| Row {
            action: r[8],
            result: r[9],
            hash: u32::from_le_bytes(r[10..14].try_into().unwrap()),
            name: String::from_utf8(r[name_at..].to_vec()).unwrap(),
        })
        .collect()
}

/// An empty volume and an empty queue.
fn start() -> MutexGuard<'static, ()> {
    let guard = fs::serial();
    NOW_MS.fetch_add(60_000, Ordering::Relaxed);
    fs::reset();
    audit::init_persist();
    refusal_svc::end();
    let _ = audit::restart_persist_after_volume_format();
    guard
}

fn flush() {
    audit::flush_pending(audit::PENDING_CAP);
    audit::flush_pending(audit::PENDING_CAP); // the sidecar
}

fn read(n: u32) {
    audit::audit_log(
        7,
        AuditAction::DataRead,
        "fs_read_file",
        AuditResult::Success,
        n,
    );
}

fn reads_in(rows: &[Row]) -> Vec<u32> {
    let ok = |r: &&Row| r.name == "fs_read_file" && r.result == 0;
    rows.iter().filter(ok).map(|r| r.hash).collect()
}

#[test]
fn a_script_with_200_refusals_and_60_reads_loses_no_row() {
    let _g = start();
    let before = audit::persist_dropped_count();
    let targets = kernel::refusals::TARGETS as u32;
    for i in 0..100 {
        // What `open()` outside of the folder writes, each time another path.
        refusal_svc::refused(
            0,
            AuditAction::DataRead,
            "sandbox: path outside /sandbox denied",
            0,
        );
        refusal_svc::refused(7, AuditAction::CapabilityDeny, "fs_read_file", i);
        if i < 60 {
            read(1_000 + i);
        }
    }
    // Nothing was written out so far: no point where a file write is legal.
    refusal_svc::end();
    flush();
    let rows = rows();
    assert_eq!(reads_in(&rows), (1_000..1_060).collect::<Vec<_>>());
    let of = |name: &str, result| {
        let same = |r: &&Row| r.name == name && r.result == result;
        rows.iter().filter(same).map(|r| r.hash).collect::<Vec<_>>()
    };
    let first: Vec<_> = (0..targets).collect();
    assert_eq!(of("fs_read_file", 2), first, "the first paths");
    assert_eq!(of("fs_read_file-again", 2), [100 - targets]);
    assert_eq!(of(kernel::refusals::MORE_TARGETS, 2), [100 - targets]);
    assert_eq!(of("sandbox: path outside /sandbox denied", 2), [0]);
    assert_eq!(of("sandbox: path outside /sandbox denied-again", 2), [99]);
    assert_eq!(rows.len(), 60 + kernel::refusals::TARGETS + 2 + 1 + 1);
    assert_eq!(audit::persist_dropped_count(), before);
    assert!(audit::verify_persisted().is_ok());
}

#[test]
fn a_loss_is_a_row_in_its_place_and_the_file_verifies() {
    let _g = start();
    let (before, cap) = (audit::persist_dropped_count(), audit::PENDING_CAP as u32);
    read(0);
    flush();
    // 300 more than fit, while nobody may write a file.
    for n in 1..=cap + 300 {
        read(n);
    }
    assert_eq!(audit::persist_dropped_count() - before, 300);
    assert_eq!(audit::pending_rows() as u32, cap + 1);
    flush();
    let rows = rows();
    assert_eq!((rows[0].hash, rows[0].name.as_str()), (0, "fs_read_file"));
    let lost = Row {
        action: AuditAction::RowsLost as u8,
        result: AuditResult::Failure as u8,
        hash: 300,
        name: audit::ROWS_LOST.into(),
    };
    assert_eq!(rows[1], lost);
    assert_eq!(reads_in(&rows[2..]), (301..=cap + 300).collect::<Vec<_>>());
    assert!(audit::verify_persisted().is_ok());
    assert!(audit::AUDIT_LOG.verify_chain().is_ok(), "the ring as well");
    // Said once.
    read(1);
    flush();
    let again = records().len();
    assert_eq!(again, rows.len() + 1);
    // The next boot goes on behind it.
    let tail = audit::chain_tail_hash();
    audit::init_persist();
    assert_eq!(audit::adopted_seed(), tail);
    read(2);
    flush();
    assert_eq!(records().len(), again + 1);
    assert!(audit::verify_persisted().is_ok());
}

/// The row of a loss is no way around the check.
#[test]
fn a_removed_or_altered_row_is_found_also_around_a_loss() {
    let _g = start();
    read(0);
    flush();
    for n in 0..=audit::PENDING_CAP as u32 {
        read(n);
    }
    flush();
    // As one file, so that the row of the loss is checked too: it rotated out.
    let good = records();
    assert_eq!(good[1][8], AuditAction::RowsLost as u8);
    put(&good);
    assert!(audit::verify_persisted().is_ok(), "also over the rotation");
    for at in [0, 1, 2, 5] {
        let mut bad = good.clone();
        bad[at][10] ^= 1;
        put(&bad);
        assert!(!audit::verify_persisted().is_ok(), "altered {at}");
        if at > 0 {
            let mut bad = good.clone();
            bad.remove(at);
            put(&bad);
            assert!(!audit::verify_persisted().is_ok(), "removed {at}");
        }
    }
    put(&good);
    assert!(audit::verify_persisted().is_ok());
}

#[test]
fn pressure_writes_the_queue_out_and_a_refusing_volume_gets_a_pause() {
    let _g = start();
    for n in 0..audit::FLUSH_AT as u32 - 1 {
        read(n);
        audit::flush_if_pressured();
    }
    assert!(records().is_empty());
    fs::set_append_failure(true);
    read(100);
    audit::flush_if_pressured();
    fs::set_append_failure(false);
    audit::flush_if_pressured();
    assert!(records().is_empty(), "not again at once");
    NOW_MS.fetch_add(5_000, Ordering::Relaxed);
    audit::flush_if_pressured();
    assert_eq!(records().len(), audit::FLUSH_AT);
    assert_eq!(audit::pending_rows(), 0);
    assert!(audit::verify_persisted().chain_ok);
}

/// Rows until the file is about to rotate.
fn fill() {
    let full = 256 * 1024 - 2 * audit::MAX_AUDIT_ENTRY_BYTES;
    while fs::get(CHAIN).map_or(0, |f| f.len()) < full {
        read(1);
        audit::flush_pending(1);
    }
}

/// One batch that rotates in its middle: nothing after it is needed for a file
/// that verifies.
#[test]
fn a_rotation_inside_a_batch_leaves_a_file_that_verifies() {
    let _g = start();
    for n in 0..4_000 {
        read(n);
    }
    audit::flush_pending(audit::PENDING_CAP);
    assert!(fs::get(PREV).is_some(), "it rotated");
    let v = audit::verify_persisted();
    assert!(v.is_ok() && v.seed_found && v.records > 0, "{v:?}");
}

/// The power goes after any commit around a rotation: the files verify, the next
/// boot goes on behind the last row there is, and its rows verify too.
#[test]
fn a_power_cut_at_any_step_of_a_rotation_is_no_tamper_verdict() {
    let _g = start();
    fill();
    for n in 0..12 {
        read(n);
    }
    fs::keep_steps();
    audit::flush_pending(audit::PENDING_CAP);
    let steps = fs::take_steps();
    let rotates = |f: &std::collections::BTreeMap<String, Vec<u8>>| f.contains_key(PREV);
    assert!(!rotates(&steps[0]) && rotates(steps.last().unwrap()));
    for (i, files) in steps.into_iter().enumerate() {
        fs::restore(files);
        let v = audit::verify_persisted();
        assert!(v.is_ok(), "step {i}: {v:?}");
        let before = records();
        let sha = |r: &Vec<u8>| kernel::crypto::sha256(r);
        audit::init_persist();
        assert_eq!(audit::adopted_seed(), before.last().map(sha), "step {i}");
        read(99);
        audit::flush_pending(audit::PENDING_CAP);
        let after = records();
        assert_eq!(after.len(), before.len() + 1, "step {i}");
        assert!(audit::verify_persisted().is_ok(), "step {i}, next boot");
    }
}

/// The first rows of a file cut off up to the one the sidecar names: the link
/// fits, the older file does not end there.
#[test]
fn a_file_without_its_first_rows_is_found() {
    let _g = start();
    for n in 0..5 {
        read(n);
    }
    flush();
    for n in 5..9 {
        read(n);
    }
    audit::flush_pending(audit::PENDING_CAP); // the sidecar names row 5 of 9
    let all = records();
    assert!(audit::verify_persisted().is_ok());
    put(&all[5..]);
    assert!(!audit::verify_persisted().is_ok());
}

/// Without a sidecar that names its last row the file does not rotate.
#[test]
fn a_refused_sidecar_puts_the_rotation_off() {
    let _g = start();
    fill();
    for n in 0..12 {
        read(n);
    }
    // The first write is that of the batch, the second that of the rotation.
    fs::fail_upsert_after(1, fs::FsError::NoBlockSpace);
    audit::flush_pending(audit::PENDING_CAP);
    assert!(audit::verify_persisted().is_ok());
    assert_eq!(audit::pending_rows(), 0);
    assert!(fs::get(PREV).is_some(), "the next row rotated it");
}

/// The operator's format after a boot without the volume: rows that were lost
/// before it are in the number too.
#[test]
fn a_format_counts_the_lost_rows_too() {
    let _g = start();
    for n in 0..audit::PENDING_CAP as u32 + 7 {
        read(n);
    }
    let (_, gone) = audit::restart_persist_after_volume_format();
    assert_eq!(gone as usize, audit::PENDING_CAP + 7);
}

#[test]
fn a_planned_restart_writes_what_waits_and_not_into_a_dead_volume() {
    let _g = start();
    for n in 0..300 {
        read(n);
    }
    fs::set_append_failure(true);
    audit::flush_before_power_off();
    assert_eq!(audit::pending_rows(), 300);
    fs::set_append_failure(false);
    audit::flush_before_power_off();
    assert_eq!(audit::pending_rows(), 0);
}

const SEED: &str = "/var/log/audit.seed";

/// The sidecar cannot be written for as long as the volume is up.  The file still rotates, at twice the size, one row says so, and the
/// verdict is neither OK nor a claim that somebody changed something.
#[test]
fn a_sidecar_that_can_never_be_written_does_not_let_the_file_grow() {
    const HARD: usize = 512 * 1024;
    let _g = start();
    read(0);
    flush();
    let _ = fs::delete_path(SEED);
    fs::set_upsert_never(Some(SEED));
    let said = |rows: &[Row]| {
        let of = |r: &&Row| r.name == audit::SEED_NOT_WRITTEN;
        rows.iter().filter(of).map(|r| r.result).collect::<Vec<_>>()
    };
    let (mut rotations, mut size, mut largest, mut notes) = (0, 0, 0, 0);
    while rotations < 4 {
        read(7);
        audit::flush_pending(audit::PENDING_CAP);
        let now = fs::get(CHAIN).unwrap().len();
        if now < size {
            rotations += 1;
            assert_eq!(
                split(PREV)
                    .last()
                    .map(|r| kernel::crypto::sha256(r))
                    .unwrap()[..],
                split(CHAIN)[0][14..46],
                "rotation {rotations}: one chain"
            );
            let v = audit::verify_persisted();
            assert!(
                !v.is_ok() && v.is_unanchored(),
                "rotation {rotations}: {v:?}"
            );
            audit::flush_pending(audit::PENDING_CAP); // the row about it
            notes += said(&rows()[split(PREV).len()..]).len();
        }
        size = fs::get(CHAIN).unwrap().len();
        largest = largest.max(now);
    }
    assert!(largest > HARD / 2 && largest < HARD, "{largest}");
    assert_eq!(notes, 1, "one row in the whole streak");
    assert!(!audit::verify_persisted().is_ok());

    // The power goes between the rename and the first row: the next boot links
    // to the older file.
    let chain = fs::get(CHAIN).unwrap();
    fs::put(PREV, &chain);
    fs::put(CHAIN, b"");
    let tail = split(PREV).last().map(|r| kernel::crypto::sha256(r));
    audit::init_persist();
    assert_eq!(audit::adopted_seed(), tail);
    read(8);
    audit::flush_pending(audit::PENDING_CAP);
    assert!(audit::verify_persisted().is_unanchored());

    // A changed row, and rows cut off at the start, are still found as such.
    for n in 0..4 {
        read(n);
    }
    audit::flush_pending(audit::PENDING_CAP);
    let good = split(CHAIN);
    let mut bad = good.clone();
    bad[1][10] ^= 1;
    put(&bad);
    let v = audit::verify_persisted();
    assert!(!v.is_ok() && !v.is_unanchored(), "changed: {v:?}");
    put(&good[2..]);
    let v = audit::verify_persisted();
    assert!(!v.is_ok() && !v.is_unanchored(), "cut: {v:?}");
    put(&good);

    // It can be written: OK again, and the next streak has its own row.
    fs::set_upsert_never(None);
    flush();
    assert!(audit::verify_persisted().is_ok());
    fs::delete_path(SEED).unwrap();
    fs::set_upsert_never(Some(SEED));
    let older = fs::get(PREV);
    while fs::get(PREV) == older {
        read(7);
        audit::flush_pending(audit::PENDING_CAP);
    }
    audit::flush_pending(audit::PENDING_CAP);
    assert_eq!(said(&rows()), [AuditResult::Failure as u8]);
    fs::reset();
}

/// The interaction log adds audit rows when it is written (its rotation has
/// one), so the audit queue comes after it.
#[test]
fn a_planned_restart_writes_the_audit_queue_after_the_interaction_log() {
    let src = include_str!("../src/kernel/power.rs");
    let body = src.split("\nfn keep_rows() {").nth(1).expect("keep_rows");
    let body = &body[..body.find("\n}\n").expect("end")];
    let at = |call: &str| body.find(call).expect(call);
    assert!(at("refusal_svc::end()") < at("audit::flush_before_power_off()"));
    assert!(at("interaction_svc::flush(") < at("audit::flush_before_power_off()"));
}

/// Writes rows until the file has rotated once more.
fn rotate() {
    let older = fs::get(PREV);
    while fs::get(PREV) == older {
        read(7);
        audit::flush_pending(audit::PENDING_CAP);
    }
}

/// Rows cut off at the start leave every other link and the sidecar's row in
/// place; the end of the older file shows it.
#[test]
fn a_missing_start_is_a_mismatch() {
    let _g = start();
    rotate();
    for n in 0..6 {
        read(n);
    }
    flush();
    let good = split(CHAIN);
    assert!(good.len() > 3 && audit::verify_persisted().is_ok());
    for cut in [1, good.len() - 1] {
        put(&good[cut..]);
        let v = audit::verify_persisted();
        assert!(v.chain_ok && v.seed_matches_tail && v.start_broken, "{v:?}");
        assert!(!v.is_ok() && !v.is_unanchored(), "{v:?}");
    }
    put(&good);
    // Restarts and rotations without a change stay OK.
    for _ in 0..3 {
        audit::init_persist();
        read(9);
        flush();
        assert!(audit::verify_persisted().is_ok());
        rotate();
        flush();
        assert!(audit::verify_persisted().is_ok());
    }
    fs::reset();
}

/// The release before did not write the sidecar before a rotation: a power cut
/// then left one that names an earlier row of the older file.
#[test]
fn an_old_sidecar_after_a_cut_rotation_links_to_the_older_files_end() {
    let _g = start();
    for n in 0..6 {
        read(n);
    }
    flush();
    let named = {
        use sha2::Digest;
        let rows = split(CHAIN);
        sha2::Sha256::digest(&rows[rows.len() - 4]).to_vec()
    };
    rotate();
    flush();
    let older = split(PREV);
    assert!(older.iter().any(|r| {
        use sha2::Digest;
        sha2::Sha256::digest(r).to_vec() == named
    }));
    for empty in [true, false] {
        fs::delete_path(CHAIN).unwrap();
        if empty {
            fs::create_file_path(CHAIN, b"").unwrap();
        }
        fs::upsert_file_path(SEED, &named).unwrap();
        audit::init_persist();
        read(1);
        flush();
        assert!(audit::verify_persisted().is_ok(), "empty: {empty}");
    }

    // Somebody removed the file itself: its last row is in neither file.
    for n in 0..6 {
        read(n);
    }
    flush();
    fs::delete_path(CHAIN).unwrap();
    audit::init_persist();
    read(1);
    flush();
    let v = audit::verify_persisted();
    assert!(!v.is_ok() && v.start_broken && !v.is_unanchored(), "{v:?}");
    fs::reset();
}

/// A sidecar that can be read and names no row says that the row is gone: a
/// changed or missing end is a MISMATCH, also after a rotation without one.
#[test]
fn a_changed_or_missing_end_is_never_called_unanchored() {
    let _g = start();
    let check = |when: &str| {
        for n in 0..6 {
            read(n);
        }
        flush();
        let good = split(CHAIN);
        assert!(audit::verify_persisted().seed_matches_tail, "{when}");
        let mut altered = good.clone();
        altered.last_mut().unwrap()[10] ^= 1;
        for bad in [&good[..good.len() - 1], &good[..1], &altered] {
            put(bad);
            let v = audit::verify_persisted();
            assert!(
                v.chain_ok && !v.is_ok() && !v.is_unanchored(),
                "{when}: {v:?}"
            );
        }
        put(&good);
        assert!(audit::verify_persisted().is_ok(), "{when}");
    };
    check("a first file");

    // The old sidecar stays readable while no new one can be written.
    fs::set_upsert_never(Some(SEED));
    read(1);
    audit::flush_pending(audit::PENDING_CAP);
    assert!(audit::verify_persisted().is_ok(), "it names an earlier row");
    rotate();
    assert!(fs::get(SEED).is_none(), "it named a row of the older file");
    assert!(audit::verify_persisted().is_unanchored());
    rotate();
    assert!(audit::verify_persisted().is_unanchored());

    fs::set_upsert_never(None);
    flush();
    check("after rotations without a sidecar");
    fs::reset();
}

/// An empty folder with that name is no reason to go without a sidecar.
#[test]
fn an_empty_folder_in_place_of_the_sidecar_goes_at_the_limit() {
    let _g = start();
    read(0);
    flush();
    fs::delete_path(SEED).unwrap();
    fs::create_dir_path(SEED).unwrap();
    rotate();
    flush();
    assert!(audit::verify_persisted().is_ok());
    assert!(rows().iter().all(|r| r.name != audit::SEED_NOT_WRITTEN));
    fs::reset();
}

/// A folder an operator could make before the names were the kernel's: the next
/// start moves it aside with what is in it.
#[test]
fn a_folder_in_place_of_an_audit_file_is_moved_aside() {
    for path in [CHAIN, PREV, SEED, "/var/log/audit.format"] {
        let _g = start();
        let _ = fs::delete_path(path);
        fs::create_dir_path(path).unwrap();
        fs::create_file_path(&format!("{path}/x"), b"mine").unwrap();
        // A name that is taken is no way to keep the folder there.
        fs::create_file_path(&format!("{path}.old0"), b"taken").unwrap();
        audit::init_persist();
        assert_eq!(fs::get(&format!("{path}.old1/x")).unwrap(), b"mine");
        rotate();
        flush();
        assert!(audit::verify_persisted().is_ok(), "{path}");
        assert!(fs::get(CHAIN).is_some() && fs::get(PREV).is_some());
        fs::reset();
    }
}

/// With no free name the folder stays, and a row says so.
#[test]
fn a_folder_that_cannot_be_moved_aside_has_a_row() {
    let _g = start();
    fs::create_dir_path(PREV).unwrap();
    for n in 0..100 {
        fs::create_file_path(&format!("{PREV}.old{n}"), b"").unwrap();
    }
    audit::init_persist();
    flush();
    assert_eq!(
        rows()
            .iter()
            .filter(|r| r.name == "audit/name-taken")
            .count(),
        1
    );
    fs::reset();
}

/// The same for a file where the folder of the logs belongs.
#[test]
fn a_file_in_place_of_the_log_folder_is_moved_aside() {
    let _g = start();
    fs::reset();
    fs::create_file_path("/var/log", b"mine").unwrap();
    audit::init_persist();
    assert_eq!(fs::get("/var/log.old0").unwrap(), b"mine");
    read(1);
    flush();
    assert!(fs::get(CHAIN).is_some_and(|c| !c.is_empty()));
    fs::reset();
}

/// `open()` reserves the size that `nexusai_fs_stat` gives, and the row of that
/// call can grow `/var/log/audit.chain`: the size is taken after it.
#[test]
fn a_script_gets_the_size_a_file_has_after_the_row_about_it() {
    let src = include_str!("../src/kernel/python.rs");
    let f = src.split("fn nexusai_fs_stat(").nth(1).expect("stat");
    let f = &f[..f.find("\n    }\n").expect("end")];
    let row = f.rfind("file_row(").expect("row");
    assert_eq!(f[row..].matches("fs::stat_path(").count(), 1);
    assert!(f[..row].find("*size_out").is_none());
    assert!(f[row..].find("fs::stat_path(") < f[row..].find("*size_out"));
}
