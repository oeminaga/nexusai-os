//! Pure v2 serialisation of one audit hash-chain record (UCF LOG-003,
//! TIME-001).  v2 inserts the packed wall stamp (`time_policy::pack_stamp`:
//! quality in bits 56..63, Unix seconds below) so persisted entries can be
//! dated and ordered across reboots (gap review 2026-09-29,
//! audit-logging-observability-02, platform-boot-time-power-02).
//!
//! Layout (little-endian):
//!   0  seq u32 (the former "timestamp": a per-boot event sequence number)
//!   4  `user_id` u32 | 8 action u8 | 9 result u8 | 10 `data_hash` u32
//!   14 `prev_entry_hash` [32] | 46 `wall_stamp` u64 | 54 `res_len` u16 | 56 resource

pub const CHAIN_HASH_BYTES: usize = 32;
pub const MAX_RESOURCE_BYTES: usize = 64;
pub const CHAIN_FORMAT_VERSION: u8 = 2;
pub const WALL_STAMP_OFFSET: usize = 46;
pub const MAX_CHAIN_RECORD_BYTES: usize =
    4 + 4 + 1 + 1 + 4 + CHAIN_HASH_BYTES + 8 + 2 + MAX_RESOURCE_BYTES;

pub struct ChainFields<'a> {
    pub seq: u32,
    pub user_id: u32,
    pub action: u8,
    pub result: u8,
    pub data_hash: u32,
    pub prev: &'a [u8; CHAIN_HASH_BYTES],
    pub wall_stamp: u64,
    pub resource: &'a [u8],
}

pub fn encode(f: &ChainFields<'_>, out: &mut [u8; MAX_CHAIN_RECORD_BYTES]) -> usize {
    out[0..4].copy_from_slice(&f.seq.to_le_bytes());
    out[4..8].copy_from_slice(&f.user_id.to_le_bytes());
    out[8] = f.action;
    out[9] = f.result;
    out[10..14].copy_from_slice(&f.data_hash.to_le_bytes());
    out[14..46].copy_from_slice(f.prev);
    out[46..54].copy_from_slice(&f.wall_stamp.to_le_bytes());
    let n = f.resource.len().min(MAX_RESOURCE_BYTES);
    out[54..56].copy_from_slice(&(n as u16).to_le_bytes());
    out[56..56 + n].copy_from_slice(&f.resource[..n]);
    56 + n
}

pub fn wall_stamp_of(rec: &[u8]) -> Option<u64> {
    let b = rec.get(WALL_STAMP_OFFSET..WALL_STAMP_OFFSET + 8)?;
    let mut v = [0u8; 8];
    v.copy_from_slice(b);
    Some(u64::from_le_bytes(v))
}
