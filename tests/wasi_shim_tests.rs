//! Host tests for the WASI preview-1 shim leaf (2026-11-04): every rule the
//! Wasm app sandbox applies to guest-supplied pointers, lengths, names and
//! paths lives in src/kernel/wasi_shim.rs so it can be proven here without a
//! kernel image.  A guest is untrusted input (UCF SBX-001, IEC 81001-5-1
//! §5.4.4): the cases below are the ones where a wrong answer would let a
//! guest read kernel memory, escape its preopen, or panic the kernel.
//! Spec: docs/superpowers/specs/2026-11-04-wasm-rust-apps-design.md.

extern crate alloc;

#[path = "../src/kernel/wasi_shim.rs"]
mod wasi_shim;

use wasi_shim::*;

#[test]
fn app_name_rules() {
    assert!(valid_app_name("hello"));
    assert!(valid_app_name("a-b_9"));
    assert!(valid_app_name(&"a".repeat(24)));
    for bad in ["", "Hello", "a/b", "..", "a.b", "é", " a"] {
        assert!(!valid_app_name(bad), "{bad:?} must be rejected");
    }
    assert!(!valid_app_name(&"a".repeat(25)));
}

#[test]
fn app_id_range() {
    assert!(!app_id_in_range(0));
    assert!(!app_id_in_range(31));
    assert!(app_id_in_range(32));
    assert!(app_id_in_range(63));
    assert!(!app_id_in_range(64));
}

#[test]
fn iovec_out_of_bounds_is_efault() {
    let mem = [0u8; 64];
    let iovs = [IoVec { ptr: 60, len: 8 }];
    assert_eq!(gather(&mem, &iovs), Err(ERRNO_FAULT));
}

#[test]
fn iovec_overflow_is_efault() {
    assert_eq!(checked_range(64, u32::MAX, 2), Err(ERRNO_FAULT));
    assert_eq!(checked_range(64, 0, 64), Ok(0..64));
    assert_eq!(checked_range(64, 64, 0), Ok(64..64));
    assert_eq!(checked_range(64, 65, 0), Err(ERRNO_FAULT));
}

#[test]
fn iovec_gather_scatter_roundtrip() {
    let mut mem = [0u8; 32];
    mem[0..3].copy_from_slice(b"hel");
    mem[10..12].copy_from_slice(b"lo");
    let iovs = [IoVec { ptr: 0, len: 3 }, IoVec { ptr: 10, len: 2 }];
    assert_eq!(gather(&mem, &iovs).unwrap(), b"hello");
    assert_eq!(scatter(&mut mem, &iovs, b"abcdef"), Ok(5));
    assert_eq!(&mem[0..3], b"abc");
    assert_eq!(&mem[10..12], b"de");
}

#[test]
fn parse_iovecs_reads_le_pairs_and_caps_count() {
    let mut mem = [0u8; 64];
    mem[0..4].copy_from_slice(&5u32.to_le_bytes());
    mem[4..8].copy_from_slice(&7u32.to_le_bytes());
    assert_eq!(
        parse_iovecs(&mem, 0, 1).unwrap(),
        vec![IoVec { ptr: 5, len: 7 }]
    );
    assert_eq!(parse_iovecs(&mem, 60, 1), Err(ERRNO_FAULT));
    assert_eq!(parse_iovecs(&mem, 0, 1025), Err(ERRNO_INVAL));
}

#[test]
fn strings_layout() {
    let items = ["hello", "--x"];
    assert_eq!(strings_sizes(&items), (2, 10));
    let mut mem = [0u8; 64];
    write_strings(&mut mem, 0, 16, &items).unwrap();
    assert_eq!(u32::from_le_bytes(mem[0..4].try_into().unwrap()), 16);
    assert_eq!(u32::from_le_bytes(mem[4..8].try_into().unwrap()), 22);
    assert_eq!(&mem[16..26], b"hello\0--x\0");
    assert_eq!(write_strings(&mut mem, 0, 60, &items), Err(ERRNO_FAULT));
}

#[test]
fn path_resolution() {
    for p in ["out.txt", "/out.txt", "./a/../out.txt", "a//..//out.txt"] {
        assert_eq!(
            resolve_guest_path("hello", 3, p).as_deref(),
            Ok("/sandbox/hello/out.txt"),
            "{p}"
        );
    }
    assert_eq!(
        resolve_guest_path("hello", 3, "d/e").as_deref(),
        Ok("/sandbox/hello/d/e")
    );
    assert_eq!(
        resolve_guest_path("hello", 3, "/").as_deref(),
        Ok("/sandbox/hello")
    );
    assert_eq!(
        resolve_guest_path("hello", 3, "../x"),
        Err(ERRNO_NOTCAPABLE)
    );
    assert_eq!(
        resolve_guest_path("hello", 3, "a/../../x"),
        Err(ERRNO_NOTCAPABLE)
    );
    assert_eq!(resolve_guest_path("hello", 4, "x"), Err(ERRNO_BADF));
    assert_eq!(resolve_guest_path("hello", 3, "a\0b"), Err(ERRNO_INVAL));
    assert_eq!(resolve_guest_path("hello", 3, ""), Err(ERRNO_INVAL));
}

#[test]
fn clock_ids() {
    assert_eq!(clock_ns(1, 1500, None), Ok(1_500_000_000));
    assert_eq!(clock_ns(2, 3, None), Ok(3_000_000));
    assert_eq!(clock_ns(0, 0, None), Err(ERRNO_INVAL));
    assert_eq!(clock_ns(0, 0, Some(2)), Ok(2_000_000));
    assert_eq!(clock_ns(9, 0, None), Err(ERRNO_INVAL));
}

#[test]
fn errno_values_match_wasi_preview1() {
    assert_eq!(
        [
            ERRNO_SUCCESS,
            ERRNO_ACCES,
            ERRNO_BADF,
            ERRNO_EXIST,
            ERRNO_FAULT,
            ERRNO_INVAL,
            ERRNO_IO,
            ERRNO_ISDIR,
            ERRNO_NOENT,
            ERRNO_NOSYS,
            ERRNO_NOTDIR,
            ERRNO_NOTCAPABLE
        ],
        [0, 2, 8, 20, 21, 28, 29, 31, 44, 52, 54, 76]
    );
}

#[test]
fn manifest_script_id_reads_offset_12_of_an_nsmf_blob() {
    let mut m = vec![0u8; 116];
    m[0..4].copy_from_slice(b"NSMF");
    m[4..6].copy_from_slice(&1u16.to_le_bytes());
    m[12..16].copy_from_slice(&40u32.to_le_bytes());
    assert_eq!(manifest_script_id(&m), Some(40));
    assert_eq!(manifest_script_id(&m[..115]), None);
    m[0] = b'X';
    assert_eq!(manifest_script_id(&m), None);
}

#[test]
fn manifest_script_id_accepts_hybrid_nsmf_and_checks_its_length() {
    let mut m = vec![0u8; NSMF_HYBRID_BYTES];
    m[0..4].copy_from_slice(b"NSMF");
    m[4..6].copy_from_slice(&2u16.to_le_bytes());
    m[12..16].copy_from_slice(&40u32.to_le_bytes());
    assert_eq!(manifest_script_id(&m), Some(40));
    assert_eq!(manifest_script_id(&m[..NSMF_HYBRID_BYTES - 1]), None);
    m[4..6].copy_from_slice(&3u16.to_le_bytes());
    assert_eq!(manifest_script_id(&m), None);
}

#[test]
fn open_intent_maps_wasi_flags_to_read_and_write_needs() {
    // wasi-libc O_RDONLY: FD_READ rights, no oflags.
    let r = open_intent(0, RIGHTS_FD_READ, 0);
    assert!(r.read && !r.write && !r.create);
    // std::fs::write: O_WRONLY|O_CREAT|O_TRUNC.
    let w = open_intent(OFLAGS_CREAT | OFLAGS_TRUNC, RIGHTS_FD_WRITE, 0);
    assert!(w.write && w.create && w.trunc && !w.read);
    // Creating or truncating needs write even if the guest asked no write right.
    assert!(open_intent(OFLAGS_CREAT, RIGHTS_FD_READ, 0).write);
    assert!(open_intent(OFLAGS_TRUNC, 0, 0).write);
    // Append is a write.
    let a = open_intent(0, RIGHTS_FD_WRITE, FDFLAGS_APPEND);
    assert!(a.write && a.append);
    // No rights at all = a read-only open (stat-like use).
    assert!(open_intent(0, 0, 0).read);
    assert!(open_intent(OFLAGS_DIRECTORY, RIGHTS_FD_READ, 0).directory);
    assert!(open_intent(OFLAGS_CREAT | OFLAGS_EXCL, RIGHTS_FD_WRITE, 0).excl);
}

#[test]
fn filestat_layout() {
    let s = encode_filestat(FILETYPE_REGULAR_FILE, 0x0102_0304_0506_0708);
    assert_eq!(s.len(), 64);
    assert_eq!(s[16], FILETYPE_REGULAR_FILE);
    assert_eq!(
        u64::from_le_bytes(s[24..32].try_into().unwrap()),
        1,
        "nlink"
    );
    assert_eq!(
        u64::from_le_bytes(s[32..40].try_into().unwrap()),
        0x0102_0304_0506_0708,
        "size"
    );
}

#[test]
fn dirents_layout_cookie_and_truncation() {
    let entries = [
        ("a.txt", FILETYPE_REGULAR_FILE),
        ("sub", FILETYPE_DIRECTORY),
    ];
    let all = encode_dirents(&entries, 0, 4096);
    assert_eq!(all.len(), 24 + 5 + 24 + 3);
    assert_eq!(
        u64::from_le_bytes(all[0..8].try_into().unwrap()),
        1,
        "d_next of entry 0"
    );
    assert_eq!(
        u32::from_le_bytes(all[16..20].try_into().unwrap()),
        5,
        "d_namlen"
    );
    assert_eq!(all[20], FILETYPE_REGULAR_FILE);
    assert_eq!(&all[24..29], b"a.txt");
    assert_eq!(
        u64::from_le_bytes(all[29..37].try_into().unwrap()),
        2,
        "d_next of entry 1"
    );
    // Resuming from cookie 1 yields only the second entry.
    let rest = encode_dirents(&entries, 1, 4096);
    assert_eq!(&rest[24..27], b"sub");
    assert_eq!(rest.len(), 27);
    // A short buffer is filled completely (the guest calls again).
    assert_eq!(encode_dirents(&entries, 0, 10).len(), 10);
    assert!(encode_dirents(&entries, 2, 4096).is_empty());
}

#[test]
fn guest_str_bounds_and_utf8() {
    let mut mem = [0u8; 16];
    mem[2..7].copy_from_slice(b"out.t");
    assert_eq!(guest_str(&mem, 2, 5), Ok("out.t"));
    assert_eq!(guest_str(&mem, 14, 5), Err(ERRNO_FAULT));
    mem[2] = 0xff;
    assert_eq!(guest_str(&mem, 2, 5), Err(ERRNO_INVAL));
}

#[test]
fn fs_error_mapping() {
    assert_eq!(fs_errno(FsErrorKind::NotFound), ERRNO_NOENT);
    assert_eq!(fs_errno(FsErrorKind::AlreadyExists), ERRNO_EXIST);
    assert_eq!(fs_errno(FsErrorKind::NotDirectory), ERRNO_NOTDIR);
    assert_eq!(fs_errno(FsErrorKind::NotFile), ERRNO_ISDIR);
    assert_eq!(fs_errno(FsErrorKind::NotEmpty), ERRNO_NOTEMPTY);
    assert_eq!(fs_errno(FsErrorKind::NameTooLong), ERRNO_NAMETOOLONG);
    assert_eq!(fs_errno(FsErrorKind::Other), ERRNO_IO);
    assert_eq!([ERRNO_NOTEMPTY, ERRNO_NAMETOOLONG], [55, 37]);
}

#[test]
fn run_end_audit_word_packs_kind_and_exit_code() {
    assert_eq!(run_end_word(OUTCOME_EXITED, 7), 0x0000_0007);
    assert_eq!(run_end_word(OUTCOME_TRAPPED, 0), 0x0100_0000);
    assert_eq!(run_end_word(OUTCOME_REFUSED, 0), 0x0500_0000);
    // Exit codes are truncated to 24 bits, never bleed into the kind byte.
    assert_eq!(run_end_word(OUTCOME_EXITED, 0xFFFF_FFFF), 0x00FF_FFFF);
    assert_eq!(
        [
            OUTCOME_EXITED,
            OUTCOME_TRAPPED,
            OUTCOME_INTERRUPTED,
            OUTCOME_TIMED_OUT,
            OUTCOME_LOAD_FAILED,
            OUTCOME_REFUSED
        ],
        [0, 1, 2, 3, 4, 5]
    );
}

// ── Final-review fixes (2026-11-04) ─────────────────────────────────────────

/// C1: 1024 iovecs each naming the whole 64 MiB memory must not become one
/// 64 GiB kernel allocation — one fd_write moves at most WRITE_CHUNK bytes
/// (a short write is legal WASI; std's write_all loops).
#[test]
fn bounded_iovecs_caps_a_whole_memory_table_at_write_chunk() {
    let iovs = vec![
        IoVec {
            ptr: 0,
            len: 64 << 20
        };
        1024
    ];
    let b = bounded_iovecs(&iovs, WRITE_CHUNK);
    assert_eq!(b.iter().map(|v| v.len as usize).sum::<usize>(), WRITE_CHUNK);
    assert_eq!(
        b,
        vec![IoVec {
            ptr: 0,
            len: WRITE_CHUNK as u32
        }]
    );
    let small = [
        IoVec { ptr: 0, len: 3 },
        IoVec { ptr: 9, len: 0 },
        IoVec { ptr: 10, len: 5 },
    ];
    assert_eq!(
        bounded_iovecs(&small, 6),
        vec![
            IoVec { ptr: 0, len: 3 },
            IoVec { ptr: 9, len: 0 },
            IoVec { ptr: 10, len: 3 }
        ]
    );
    assert_eq!(WRITE_CHUNK, 16 * 1024);
}

/// I1: renaming the preopen root, or a directory into its own subtree,
/// would orphan the subtree in EFS2.
#[test]
fn rename_guard_refuses_root_and_self_nesting() {
    let r = "/sandbox/hello";
    assert_eq!(
        rename_check("hello", r, "/sandbox/hello/x"),
        Err(ERRNO_ACCES)
    );
    assert_eq!(
        rename_check("hello", "/sandbox/hello/x", r),
        Err(ERRNO_ACCES)
    );
    assert_eq!(
        rename_check("hello", "/sandbox/hello/a", "/sandbox/hello/a/b"),
        Err(ERRNO_INVAL)
    );
    assert_eq!(
        rename_check("hello", "/sandbox/hello/a", "/sandbox/hello/ab"),
        Ok(())
    );
    assert_eq!(
        rename_check("hello", "/sandbox/hello/a", "/sandbox/hello/b/a"),
        Ok(())
    );
}

/// I3: all of a run's open-file buffers share one kernel byte budget.
#[test]
fn file_budget_is_shared_and_overflow_safe() {
    assert_eq!(budget_take(0, 10, 16), Ok(10));
    assert_eq!(budget_take(10, 6, 16), Ok(16));
    assert_eq!(budget_take(10, 7, 16), Err(ERRNO_NOSPC));
    assert_eq!(budget_take(usize::MAX, 1, usize::MAX), Err(ERRNO_NOSPC));
    assert_eq!(ERRNO_NOSPC, 51);
    assert_eq!(RUN_FILE_BUDGET, 32 << 20);
}
