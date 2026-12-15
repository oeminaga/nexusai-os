//! Host tests for `src/kernel/exfat_view.rs` (2026-11-21, USB read-only
//! drive plan Task 1).  The view is what a PC mounts as a write-protected
//! stick: a wrong checksum or a stale bitmap bit is a drive Windows offers to
//! "scan and fix" (and cannot, it is read-only) or macOS refuses to mount.
//! These tests parse the generated sectors back with the exFAT specification
//! (Microsoft, 2019) rules; Task 2 runs the real `fsck_exfat`.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/exfat_view.rs"]
mod exfat_view;

use exfat_view::*;

const MIB: u64 = 1 << 20;

fn params(volume_bytes: u64, free_bytes: u64) -> Params {
    Params {
        volume_bytes,
        free_bytes,
        serial: 0x1234_5678,
    }
}

fn entry(path: &str, size: u64, id: u32) -> Entry {
    Entry {
        path: path.into(),
        size,
        mtime_unix: 1_700_000_000,
        id,
    }
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// Reads `n` sectors from `lba`; file sectors are filled with the byte
/// `id as u8` so tests can tell them apart.
fn read(v: &Volume, lba: u64, n: usize) -> Vec<u8> {
    let mut out = vec![0xEEu8; n * SECTOR];
    let ok = v.read(lba, &mut out, &mut |id, _off, buf| {
        buf.fill(id as u8);
        true
    });
    assert!(ok);
    out
}

struct Geo {
    spc: u64,
    heap: u64,
    clusters: u32,
    root: u32,
}

fn geo(v: &Volume) -> Geo {
    let b = read(v, 0, 1);
    Geo {
        spc: 1 << b[109],
        heap: u64::from(u32_at(&b, 88)),
        clusters: u32_at(&b, 92),
        root: u32_at(&b, 96),
    }
}

fn cluster_lba(g: &Geo, c: u32) -> u64 {
    g.heap + u64::from(c - 2) * g.spc
}

/// The root directory's entries (root is one contiguous run in these tests).
fn root_entries(v: &Volume) -> Vec<[u8; 32]> {
    let g = geo(v);
    let raw = read(v, cluster_lba(&g, g.root), g.spc as usize);
    let mut out = Vec::new();
    for e in raw.chunks(32) {
        if e[0] == 0 {
            break;
        }
        out.push(e.try_into().unwrap());
    }
    out
}

struct FileSet {
    name: String,
    attrs: u16,
    flags: u8,
    first_cluster: u32,
    valid_len: u64,
    data_len: u64,
}

fn checksum16(set: &[[u8; 32]]) -> u16 {
    let mut c: u16 = 0;
    for (i, e) in set.iter().enumerate() {
        for (j, &b) in e.iter().enumerate() {
            if i == 0 && (j == 2 || j == 3) {
                continue;
            }
            c = c.rotate_right(1).wrapping_add(u16::from(b));
        }
    }
    c
}

/// Up-cases with the spec's ASCII rule; enough for the names these tests use.
fn name_hash(name: &[u16]) -> u16 {
    let mut h: u16 = 0;
    for &ch in name {
        let up = if (u16::from(b'a')..=u16::from(b'z')).contains(&ch) {
            ch - 32
        } else {
            ch
        };
        for b in up.to_le_bytes() {
            h = h.rotate_right(1).wrapping_add(u16::from(b));
        }
    }
    h
}

/// Parses every File directory entry set in `entries`, checking SetChecksum
/// and NameHash on the way.
fn file_sets(entries: &[[u8; 32]]) -> Vec<FileSet> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        let e = &entries[i];
        if e[0] != 0x85 {
            i += 1;
            continue;
        }
        let n = usize::from(e[1]);
        let set = &entries[i..=i + n];
        assert_eq!(u16_at(e, 2), checksum16(set), "SetChecksum");
        let s = &set[1];
        assert_eq!(s[0], 0xC0);
        let name_len = usize::from(s[3]);
        let mut name = Vec::new();
        for f in &set[2..] {
            assert_eq!(f[0], 0xC1);
            for k in 0..15 {
                name.push(u16_at(f, 2 + 2 * k));
            }
        }
        name.truncate(name_len);
        assert_eq!(n, 1 + name_len.div_ceil(15), "SecondaryCount");
        assert_eq!(u16_at(s, 4), name_hash(&name), "NameHash");
        out.push(FileSet {
            name: String::from_utf16(&name).unwrap(),
            attrs: u16_at(e, 4),
            flags: s[1],
            first_cluster: u32_at(s, 20),
            valid_len: u64_at(s, 8),
            data_len: u64_at(s, 24),
        });
        i += n + 1;
    }
    out
}

fn boot_checksum(sectors: &[u8]) -> u32 {
    let mut c: u32 = 0;
    for (i, &b) in sectors.iter().enumerate() {
        if i == 106 || i == 107 || i == 112 {
            continue;
        }
        c = c.rotate_right(1).wrapping_add(u32::from(b));
    }
    c
}

#[test]
fn cluster_size_follows_windows_table() {
    assert_eq!(cluster_bytes_for(200 << 20), 4096);
    assert_eq!(cluster_bytes_for(16u64 << 30), 32 * 1024);
    assert_eq!(cluster_bytes_for(128u64 << 30), 128 * 1024);
}

#[test]
fn boot_sector_and_checksum() {
    let v = Volume::build(&[entry("a.zip", 5000, 1)], &params(200 * MIB, 100 * MIB)).unwrap();
    let region = read(&v, 0, 24);
    let b0 = &region[..SECTOR];
    assert_eq!(&b0[0..3], &[0xEB, 0x76, 0x90]);
    assert_eq!(&b0[3..11], b"EXFAT   ");
    assert!(b0[11..64].iter().all(|&x| x == 0), "MustBeZero");
    assert_eq!(&b0[510..512], &[0x55, 0xAA]);
    assert_eq!(u64_at(b0, 72), v.sectors());
    assert_eq!(b0[108], 9);
    assert_eq!(1u32 << (b0[108] + b0[109]), v.cluster_bytes());
    assert_eq!(u16_at(b0, 104), 0x0100);
    assert_eq!(b0[110], 1);
    assert_eq!(u32_at(b0, 100), 0x1234_5678);
    // Extended boot sectors 1..=8 carry the 0xAA550000 signature.
    for s in 1..=8 {
        assert_eq!(
            &region[s * SECTOR + 508..s * SECTOR + 512],
            &[0, 0, 0x55, 0xAA]
        );
    }
    let sum = boot_checksum(&region[..11 * SECTOR]);
    for w in region[11 * SECTOR..12 * SECTOR].chunks(4) {
        assert_eq!(u32_at(w, 0), sum);
    }
    assert_eq!(&region[..12 * SECTOR], &region[12 * SECTOR..]);
}

#[test]
fn upcase_table_is_the_spec_default() {
    let v = Volume::build(&[], &params(200 * MIB, 100 * MIB)).unwrap();
    let g = geo(&v);
    let up = root_entries(&v).into_iter().find(|e| e[0] == 0x82).unwrap();
    assert_eq!(u32_at(&up, 4), 0xE619_D30D);
    assert_eq!(u64_at(&up, 24), 5836);
    let raw = read(&v, cluster_lba(&g, u32_at(&up, 20)), 12);
    let mut c: u32 = 0;
    for &b in &raw[..5836] {
        c = c.rotate_right(1).wrapping_add(u32::from(b));
    }
    assert_eq!(c, 0xE619_D30D);
    // 'a' (index 0x61) maps to 'A'.
    assert_eq!(u16_at(&raw, 0x61 * 2), 0x41);
}

#[test]
fn files_are_contiguous_nofatchain_with_a_gap() {
    let v = Volume::build(
        &[entry("a.zip", 10_000, 1), entry("b.zip", 3, 2)],
        &params(200 * MIB, 100 * MIB),
    )
    .unwrap();
    let sets = file_sets(&root_entries(&v));
    assert_eq!(sets.len(), 2);
    for s in &sets {
        assert_eq!(s.flags & 0x02, 0x02, "NoFatChain");
        assert_eq!(s.attrs & 0x10, 0, "not a directory");
    }
    let a = sets.iter().find(|s| s.name == "a.zip").unwrap();
    let b = sets.iter().find(|s| s.name == "b.zip").unwrap();
    let per = 10_000u64.div_ceil(u64::from(v.cluster_bytes())) as u32;
    assert_eq!(b.first_cluster, a.first_cluster + per + 1);
    // Data of a file comes from fill with that file's id.
    let g = geo(&v);
    assert_eq!(read(&v, cluster_lba(&g, a.first_cluster), 1)[0], 1);
    assert_eq!(read(&v, cluster_lba(&g, b.first_cluster), 1)[0], 2);
    assert_eq!(v.shown_name(2), Some("b.zip"));
    assert_eq!(v.shown_name(9), None);
}

#[test]
fn readahead_gap_belongs_to_no_file() {
    let v = Volume::build(
        &[entry("a.zip", 4096 * 3, 1), entry("b.zip", 100, 2)],
        &params(200 * MIB, 100 * MIB),
    )
    .unwrap();
    let g = geo(&v);
    let sets = file_sets(&root_entries(&v));
    let a = sets.iter().find(|s| s.name == "a.zip").unwrap();
    let gap = a.first_cluster + 3;
    let gap_lba = cluster_lba(&g, gap);
    assert!(v.files_in(gap_lba, g.spc as u32).is_empty());
    // The gap reads as zeros, not as b's data.
    assert!(read(&v, gap_lba, g.spc as usize).iter().all(|&x| x == 0));
    // A read spanning the end of A into the gap touches only A.
    assert_eq!(v.files_in(gap_lba - 1, 1 + g.spc as u32), vec![1]);
    // One more sector reaches b.
    let mut both = v.files_in(gap_lba - 1, 2 + g.spc as u32);
    both.sort_unstable();
    assert_eq!(both, vec![1, 2]);
}

/// (zero bits, one bits) of the allocation bitmap over ClusterCount.
fn bitmap_bits(v: &Volume) -> (u64, u64) {
    let g = geo(v);
    let bm = root_entries(v).into_iter().find(|e| e[0] == 0x81).unwrap();
    assert_eq!(u32_at(&bm, 20), 2, "bitmap at cluster 2");
    let len = u64_at(&bm, 24) as usize;
    assert_eq!(len, (g.clusters as usize).div_ceil(8));
    let raw = read(v, cluster_lba(&g, 2), len.div_ceil(SECTOR));
    let ones: u64 = (0..g.clusters as usize)
        .filter(|&c| raw[c / 8] & (1 << (c % 8)) != 0)
        .count() as u64;
    (u64::from(g.clusters) - ones, ones)
}

#[test]
fn free_space_matches_params() {
    let free = 77 * MIB + 1234;
    let files = [entry("a.zip", 5 * MIB, 1), entry("rec/x.wav", 70_000, 2)];
    let v = Volume::build(&files, &params(200 * MIB, free)).unwrap();
    let g = geo(&v);
    let cb = u64::from(v.cluster_bytes());
    let (zero, ones) = bitmap_bits(&v);
    assert_eq!(zero * cb, free / cb * cb);
    // Every allocated cluster has an owner: bitmap + up-case (2) + root (1)
    // + rec/ (1) + a.zip (1280) + x.wav (18).
    let bitmap_clusters = u64::from(g.clusters).div_ceil(8).div_ceil(cb);
    assert_eq!(ones, bitmap_clusters + 2 + 1 + 1 + 1280 + 18);
    // The volume is sized to its content, not to the card.
    assert_eq!(v.sectors(), g.heap + u64::from(g.clusters) * g.spc);
    assert!(v.sectors() < (200 * MIB) / SECTOR as u64);
    assert_eq!(u64_at(&read(&v, 0, 1), 72), v.sectors());
    // The cluster size follows the card, whatever is exported.
    assert_eq!(v.cluster_bytes(), cluster_bytes_for(200 * MIB));
}

#[test]
fn free_space_capped_by_the_card() {
    let files = [entry("a.zip", 5 * MIB, 1)];
    let v = Volume::build(&files, &params(200 * MIB, 10 << 30)).unwrap();
    let g = geo(&v);
    // The cap binds: the volume is the whole card and shows what remains.
    assert_eq!(v.sectors(), (200 * MIB) / SECTOR as u64);
    let (zero, ones) = bitmap_bits(&v);
    assert_eq!(zero + ones, u64::from(g.clusters));
    let cb = u64::from(v.cluster_bytes());
    let bitmap_clusters = u64::from(g.clusters).div_ceil(8).div_ceil(cb);
    assert_eq!(ones, bitmap_clusters + 2 + 1 + 1280);
}

#[test]
fn zero_length_and_odd_size_files() {
    let v = Volume::build(
        &[entry("empty.txt", 0, 1), entry("odd.bin", 1000, 2)],
        &params(200 * MIB, 100 * MIB),
    )
    .unwrap();
    let g = geo(&v);
    let sets = file_sets(&root_entries(&v));
    let e = sets.iter().find(|s| s.name == "empty.txt").unwrap();
    assert_eq!((e.first_cluster, e.data_len, e.valid_len), (0, 0, 0));
    // Windows writes AllocationPossible only (no NoFatChain) for empty files.
    assert_eq!(e.flags, 0x01);
    let o = sets.iter().find(|s| s.name == "odd.bin").unwrap();
    assert_eq!(o.valid_len, 1000);
    assert_eq!(o.data_len, 1000);
    let lba = cluster_lba(&g, o.first_cluster) + 1;
    let mut calls = Vec::new();
    let mut out = vec![0xEEu8; SECTOR];
    assert!(v.read(lba, &mut out, &mut |id, off, buf| {
        calls.push((id, off, buf.len()));
        buf.fill(0xAB);
        true
    }));
    assert_eq!(calls, vec![(2, 512, 488)]);
    assert!(out[..488].iter().all(|&x| x == 0xAB));
    assert!(out[488..].iter().all(|&x| x == 0), "past EOF is zero");
    // A failing fill fails the read.
    assert!(!v.read(lba, &mut out, &mut |_, _, _| false));
}

#[test]
fn forbidden_chars_and_case_collisions_are_renamed() {
    let v = Volume::build(
        &[
            entry("a:b", 10, 1),
            entry("Rec.wav", 10, 2),
            entry("rec.wav", 10, 3),
            entry("q\"*<>?\\|\u{1}.txt", 10, 4),
        ],
        &params(200 * MIB, 100 * MIB),
    )
    .unwrap();
    assert_eq!(v.shown_name(1), Some("a_b"));
    assert_eq!(v.shown_name(2), Some("Rec.wav"));
    assert_eq!(v.shown_name(3), Some("rec (2).wav"));
    assert_eq!(v.shown_name(4), Some("q________.txt"));
    // file_sets() checks NameHash and SetChecksum of every set.
    let mut names: Vec<String> = file_sets(&root_entries(&v))
        .into_iter()
        .map(|s| s.name)
        .collect();
    names.sort();
    assert_eq!(names, ["Rec.wav", "a_b", "q________.txt", "rec (2).wav"]);
}

#[test]
fn nested_paths_become_directories() {
    let v = Volume::build(
        &[
            entry("rec/x.wav", 10, 1),
            entry("rec/deep/y.wav", 20, 2),
            entry("top.txt", 5, 3),
        ],
        &params(200 * MIB, 100 * MIB),
    )
    .unwrap();
    let g = geo(&v);
    let sets = file_sets(&root_entries(&v));
    let rec = sets.iter().find(|s| s.name == "rec").unwrap();
    assert_eq!(rec.attrs & 0x10, 0x10);
    assert_eq!(rec.flags & 0x03, 0x03);
    assert_eq!(rec.data_len, u64::from(v.cluster_bytes()));
    assert_eq!(rec.valid_len, rec.data_len);
    let raw = read(&v, cluster_lba(&g, rec.first_cluster), g.spc as usize);
    let entries: Vec<[u8; 32]> = raw
        .chunks(32)
        .take_while(|e| e[0] != 0)
        .map(|e| e.try_into().unwrap())
        .collect();
    let mut names: Vec<String> = file_sets(&entries).into_iter().map(|s| s.name).collect();
    names.sort();
    assert_eq!(names, ["deep", "x.wav"]);
    assert_eq!(v.shown_name(2), Some("y.wav"));
}

#[test]
fn same_dir_name_under_different_parents_stays_separate() {
    // The directory index keys on (parent, name): `a/x` and `b/x` are two
    // directories, and repeated components reuse the one already made.
    let v = Volume::build(
        &[
            entry("a/x/f1", 1, 1),
            entry("b/x/f2", 2, 2),
            entry("a/x/f3", 3, 3),
        ],
        &params(200 * MIB, 100 * MIB),
    )
    .unwrap();
    let g = geo(&v);
    let root = file_sets(&root_entries(&v));
    let mut top: Vec<&str> = root.iter().map(|s| s.name.as_str()).collect();
    top.sort_unstable();
    assert_eq!(top, ["a", "b"]);
    let children = |dir: &FileSet| -> Vec<FileSet> {
        let raw = read(&v, cluster_lba(&g, dir.first_cluster), g.spc as usize);
        let e: Vec<[u8; 32]> = raw
            .chunks(32)
            .take_while(|e| e[0] != 0)
            .map(|e| e.try_into().unwrap())
            .collect();
        file_sets(&e)
    };
    let mut leaves = Vec::new();
    for t in ["a", "b"] {
        let d = root.iter().find(|s| s.name == t).unwrap();
        let xs = children(d);
        assert_eq!(xs.len(), 1, "{t} holds one x");
        let mut names: Vec<String> = children(&xs[0]).into_iter().map(|s| s.name).collect();
        names.sort();
        leaves.push(names);
    }
    assert_eq!(leaves, [vec!["f1", "f3"], vec!["f2"]]);
}

#[test]
fn empty_volume_is_valid() {
    let v = Volume::build(&[], &params(200 * MIB, 100 * MIB)).unwrap();
    let root = root_entries(&v);
    let types: Vec<u8> = root.iter().map(|e| e[0]).collect();
    assert_eq!(types, vec![0x83, 0x81, 0x82]);
    let label = &root[0];
    assert_eq!(label[1], 7);
    let name: Vec<u16> = (0..7).map(|k| u16_at(label, 2 + 2 * k)).collect();
    assert_eq!(String::from_utf16(&name).unwrap(), "NEXUSAI");
    assert!(v.files_in(0, v.sectors() as u32).is_empty());
}

#[test]
fn too_small_volume_is_refused() {
    assert!(matches!(
        Volume::build(&[entry("big.bin", 300 * MIB, 1)], &params(200 * MIB, 0)),
        Err(ViewError::VolumeTooSmall)
    ));
    assert!(matches!(
        Volume::build(&[], &params(4096, 0)),
        Err(ViewError::VolumeTooSmall)
    ));
}

#[test]
fn too_many_entries_is_refused() {
    let many: Vec<Entry> = (0..65_537).map(|i| entry("f", 0, i)).collect();
    assert!(matches!(
        Volume::build(&many, &params(200 * MIB, 0)),
        Err(ViewError::TooManyEntries)
    ));
}

#[test]
fn fat_chains_only_the_system_objects() {
    let v = Volume::build(&[entry("a.zip", 10_000, 1)], &params(200 * MIB, 10 << 30)).unwrap();
    let b0 = read(&v, 0, 1);
    let fat = read(&v, u64::from(u32_at(&b0, 80)), 1);
    let g = geo(&v);
    let at = |c: u32| u32_at(&fat, c as usize * 4);
    assert_eq!((at(0), at(1)), (0xFFFF_FFF8, 0xFFFF_FFFF));
    // Free space past the card: the volume is the whole card, 200 MiB /
    // 4 KiB ~ 51200 clusters: bitmap 6400 B = clusters 2..=3,
    // up-case 5836 B = 4..=5, root directory 6; each run chained.
    let eoc = 0xFFFF_FFFF;
    assert_eq!((at(2), at(3), at(4), at(5)), (3, eoc, 5, eoc));
    assert_eq!(g.root, 6);
    assert_eq!(at(6), eoc);
    // a.zip is NoFatChain: its FAT entries stay zero.
    let a = &file_sets(&root_entries(&v))[0];
    assert_eq!(at(a.first_cluster), 0);
}

#[test]
fn volume_length_is_at_least_one_mib() {
    // §3.1.5: VolumeLength >= 2^20 bytes, even with nothing to show.
    let v = Volume::build(&[], &params(64 * MIB, 0)).unwrap();
    assert!(v.sectors() >= 2048, "sectors = {}", v.sectors());
    assert_eq!(u64_at(&read(&v, 0, 1), 72), v.sectors());
    // The bitmap must still cover every cluster.
    let (zero, ones) = bitmap_bits(&v);
    assert_eq!(zero + ones, u64::from(geo(&v).clusters));
}

#[test]
fn zero_mtime_encodes_1980_01_01() {
    let mut e = entry("a.txt", 5, 1);
    e.mtime_unix = 0;
    let v = Volume::build(&[e], &params(200 * MIB, 100 * MIB)).unwrap();
    let raw = read(&v, cluster_lba(&geo(&v), geo(&v).root), 1);
    let f = raw.chunks(32).find(|c| c[0] == 0x85).expect("file entry");
    for o in [8, 12, 16] {
        assert_eq!(u32_at(f, o), 0x0021_0000, "timestamp at {o}");
    }
}

/// Byte `off` of file `id` in the round-trip test.
fn pattern(id: u32, off: u64) -> u8 {
    (off.wrapping_mul(131).wrapping_add(u64::from(id) * 7) >> 3) as u8 ^ (off >> 8) as u8
}

fn run_ok(cmd: &mut std::process::Command, what: &str) {
    let out = cmd.output().unwrap_or_else(|e| panic!("{what}: {e}"));
    assert!(
        out.status.success(),
        "{what} failed: {:?}\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn have(tool: &str) -> bool {
    std::process::Command::new("sh")
        .args(["-c", &format!("command -v {tool}")])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Run with `make test-exfat-view` (needs fsck_exfat + hdiutil on macOS, or
/// fsck.exfat on Linux).
#[test]
#[ignore]
fn os_tools_accept_the_volume() {
    use std::io::Write;
    let files = [
        ("a.txt", 1000u64, 1u32),
        ("empty.bin", 0, 2),
        ("big.bin", 3 * MIB, 3),
        ("rec/x:y.wav", 70 * 1024, 4),
        ("Rec.wav", 4321, 5),
        ("rec.wav", 99, 6),
    ];
    let entries: Vec<Entry> = files.iter().map(|&(p, s, i)| entry(p, s, i)).collect();
    let v = Volume::build(&entries, &params(64 * MIB, 8 * MIB)).unwrap();
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let img = dir.join("exfat_view.img");
    // The image and the mount dir go even when an assertion panics.
    struct Cleanup(std::path::PathBuf, std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_dir(&self.1);
        }
    }
    let _cleanup = Cleanup(img.clone(), dir.join("exfat_view_mnt"));
    {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&img).unwrap());
        let mut sec = vec![0u8; SECTOR];
        for lba in 0..v.sectors() {
            let ok = v.read(lba, &mut sec, &mut |id, off, buf| {
                for (k, b) in buf.iter_mut().enumerate() {
                    *b = pattern(id, off + k as u64);
                }
                true
            });
            assert!(ok);
            f.write_all(&sec).unwrap();
        }
        f.flush().unwrap();
    }
    let size = std::fs::metadata(&img).unwrap().len();
    assert_eq!(size, v.sectors() * SECTOR as u64);

    if cfg!(target_os = "macos") {
        // A deliberate manual gate: on a Mac both tools ship with the OS, so
        // a missing one is a broken run, not a skip.
        assert!(
            have("fsck_exfat") && have("hdiutil"),
            "macOS needs both fsck_exfat and hdiutil for this gate"
        );
        use std::process::Command;
        // fsck_exfat needs a block device (it ioctls the block count), so
        // attach the image without mounting and check the raw node.
        let out = Command::new("hdiutil")
            .args(["attach", "-readonly", "-nomount", "-nobrowse"])
            .arg(&img)
            .output()
            .unwrap();
        assert!(out.status.success(), "hdiutil attach -nomount failed");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let node = text
            .split_whitespace()
            .find(|w| w.starts_with("/dev/disk"))
            .expect("disk node")
            .to_string();
        let fsck = Command::new("fsck_exfat")
            .arg("-n")
            .arg(node.replace("/dev/disk", "/dev/rdisk"))
            .output();
        let _ = Command::new("hdiutil")
            .args(["detach", "-force", &node])
            .output();
        let fsck = fsck.unwrap();
        assert!(
            fsck.status.success(),
            "fsck_exfat failed: {:?}\n{}{}",
            fsck.status,
            String::from_utf8_lossy(&fsck.stdout),
            String::from_utf8_lossy(&fsck.stderr)
        );
        let mnt = dir.join("exfat_view_mnt");
        std::fs::create_dir_all(&mnt).unwrap();
        run_ok(
            Command::new("hdiutil")
                .args(["attach", "-readonly", "-nobrowse", "-mountpoint"])
                .arg(&mnt)
                .arg(&img),
            "hdiutil attach",
        );
        // Detach even when an assertion fails.
        struct Detach(std::path::PathBuf);
        impl Drop for Detach {
            fn drop(&mut self) {
                let _ = Command::new("hdiutil")
                    .args(["detach", "-force"])
                    .arg(&self.0)
                    .output();
            }
        }
        let _guard = Detach(mnt.clone());
        let mut seen = Vec::new();
        for e in &entries {
            let shown = v.shown_name(e.id).unwrap();
            let rel = match e.path.rsplit_once('/') {
                Some((d, _)) => format!("{d}/{shown}"),
                None => shown.to_string(),
            };
            let got = std::fs::read(mnt.join(&rel)).unwrap_or_else(|er| panic!("{rel}: {er}"));
            assert_eq!(got.len() as u64, e.size, "{rel} length");
            for (k, &b) in got.iter().enumerate() {
                assert_eq!(b, pattern(e.id, k as u64), "{rel} byte {k}");
            }
            seen.push(rel);
        }
        // Names: the colon became '_'; exactly one of the case pair got (2).
        assert!(seen.contains(&"rec/x_y.wav".to_string()), "{seen:?}");
        let pair: Vec<&String> = seen
            .iter()
            .filter(|n| matches!(n.to_lowercase().as_str(), "rec.wav" | "rec (2).wav"))
            .collect();
        assert_eq!(pair.len(), 2);
        assert!(
            pair.iter()
                .any(|n| n.as_str() == "rec (2).wav" || n.as_str() == "Rec (2).wav"),
            "{pair:?}"
        );
        // Nothing extra is listed.
        let mut top: Vec<String> = std::fs::read_dir(&mnt)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| !n.starts_with('.'))
            .collect();
        top.sort();
        assert_eq!(top.len(), 6, "{top:?}"); // a, empty, big, rec/, Rec.wav, rec (2).wav
    } else if have("fsck.exfat") {
        run_ok(
            std::process::Command::new("fsck.exfat").arg("-n").arg(&img),
            "fsck.exfat",
        );
    } else {
        eprintln!("skipped: no fsck.exfat found");
    }
}
