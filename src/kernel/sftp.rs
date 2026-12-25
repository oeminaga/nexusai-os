// SFTP (SSH File Transfer Protocol) Server for NexusAI OS
//
// Implements SFTP version 3 (RFC draft-ietf-secsh-filexfer-02)
// Runs as an SSH subsystem over encrypted SSH channels
//
// Features:
//  - File upload/download (OPEN, READ, WRITE, CLOSE)
//  - Directory listing (OPENDIR, READDIR)
//  - File operations (REMOVE, RENAME, MKDIR, RMDIR)
//  - File attributes (STAT, LSTAT, FSTAT)
//  - Standards-compliant for use with sftp, scp, rsync, FileZilla, etc.

use crate::kernel::fs;
use alloc::format;
use alloc::string::String;
use alloc::string::ToString;
use alloc::vec::Vec;

const SFTP_VERSION: u32 = 3;
// Match OpenSSH's usual request size without exceeding sshd's SFTP packet
// limit. The progress-loop drain/backoff handles the resulting output burst.
const SFTP_READ_DATA_MAX: usize = 32 * 1024;

// SFTP Packet Types (RFC draft-ietf-secsh-filexfer-02)
const SSH_FXP_INIT: u8 = 1;
const SSH_FXP_VERSION: u8 = 2;
const SSH_FXP_OPEN: u8 = 3;
const SSH_FXP_CLOSE: u8 = 4;
const SSH_FXP_READ: u8 = 5;
const SSH_FXP_WRITE: u8 = 6;
const SSH_FXP_LSTAT: u8 = 7;
const SSH_FXP_FSTAT: u8 = 8;
const SSH_FXP_SETSTAT: u8 = 9;
const SSH_FXP_FSETSTAT: u8 = 10;
const SSH_FXP_OPENDIR: u8 = 11;
const SSH_FXP_READDIR: u8 = 12;
const SSH_FXP_REMOVE: u8 = 13;
const SSH_FXP_MKDIR: u8 = 14;
const SSH_FXP_RMDIR: u8 = 15;
const SSH_FXP_REALPATH: u8 = 16;
const SSH_FXP_STAT: u8 = 17;
const SSH_FXP_RENAME: u8 = 18;
const SSH_FXP_READLINK: u8 = 19;
const SSH_FXP_SYMLINK: u8 = 20;
const SSH_FXP_STATUS: u8 = 101;
const SSH_FXP_HANDLE: u8 = 102;
const SSH_FXP_DATA: u8 = 103;
const SSH_FXP_NAME: u8 = 104;
const SSH_FXP_ATTRS: u8 = 105;

// SFTP File Open Flags
const SSH_FXF_READ: u32 = 0x0000_0001;
const SSH_FXF_WRITE: u32 = 0x0000_0002;
const SSH_FXF_APPEND: u32 = 0x0000_0004;
const SSH_FXF_CREAT: u32 = 0x0000_0008;
const SSH_FXF_TRUNC: u32 = 0x0000_0010;
const SSH_FXF_EXCL: u32 = 0x0000_0020;

// SFTP Status Codes
const SSH_FX_OK: u32 = 0;
const SSH_FX_EOF: u32 = 1;
const SSH_FX_NO_SUCH_FILE: u32 = 2;
const SSH_FX_PERMISSION_DENIED: u32 = 3;
const SSH_FX_FAILURE: u32 = 4;
const SSH_FX_BAD_MESSAGE: u32 = 5;
const SSH_FX_NO_CONNECTION: u32 = 6;
const SSH_FX_CONNECTION_LOST: u32 = 7;
const SSH_FX_OP_UNSUPPORTED: u32 = 8;

// File attribute flags
const SSH_FILEXFER_ATTR_SIZE: u32 = 0x0000_0001;
const SSH_FILEXFER_ATTR_UIDGID: u32 = 0x0000_0002;
const SSH_FILEXFER_ATTR_PERMISSIONS: u32 = 0x0000_0004;
const SSH_FILEXFER_ATTR_ACMODTIME: u32 = 0x0000_0008;

// Maximum open file handles
const MAX_HANDLES: usize = 32;

/// File handle state
struct FileHandle {
    active: bool,
    handle_id: u32,
    path: String,
    is_dir: bool,
    read_mode: bool,
    write_mode: bool,
    /// Any WRITE chunk landed on this handle — audited once at CLOSE (one
    /// row per uploaded file, not one per chunk; 2026-10-20 audit gap
    /// closure).
    wrote: bool,
    offset: usize,
    dir_entries_sent: usize,
}

impl FileHandle {
    const fn new() -> Self {
        Self {
            active: false,
            handle_id: 0,
            path: String::new(),
            is_dir: false,
            read_mode: false,
            write_mode: false,
            offset: 0,
            wrote: false,
            dir_entries_sent: 0,
        }
    }
}

/// SFTP Session state
pub struct SftpSession {
    initialized: bool,
    handles: [FileHandle; MAX_HANDLES],
    next_handle_id: u32,
}

impl SftpSession {
    pub fn new() -> Self {
        const INIT_HANDLE: FileHandle = FileHandle::new();
        Self {
            initialized: false,
            handles: [INIT_HANDLE; MAX_HANDLES],
            next_handle_id: 1,
        }
    }

    /// Process an SFTP packet and generate response
    pub fn process_packet(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        if packet.len() < 5 {
            return Err("Packet too short");
        }

        let packet_type = packet[0];

        match packet_type {
            SSH_FXP_INIT => self.handle_init(packet),
            SSH_FXP_OPEN => self.handle_open(packet),
            SSH_FXP_CLOSE => self.handle_close(packet),
            SSH_FXP_READ => self.handle_read(packet),
            SSH_FXP_WRITE => self.handle_write(packet),
            SSH_FXP_STAT | SSH_FXP_LSTAT => self.handle_stat(packet),
            SSH_FXP_FSTAT => self.handle_fstat(packet),
            SSH_FXP_OPENDIR => self.handle_opendir(packet),
            SSH_FXP_READDIR => self.handle_readdir(packet),
            SSH_FXP_REMOVE => self.handle_remove(packet),
            SSH_FXP_MKDIR => self.handle_mkdir(packet),
            SSH_FXP_RMDIR => self.handle_rmdir(packet),
            SSH_FXP_REALPATH => self.handle_realpath(packet),
            SSH_FXP_RENAME => self.handle_rename(packet),
            SSH_FXP_SETSTAT | SSH_FXP_FSETSTAT => {
                // Ignore setstat - return OK
                let request_id = read_u32(&packet[1..5]);
                Ok(encode_status(request_id, SSH_FX_OK, "OK"))
            }
            SSH_FXP_READLINK | SSH_FXP_SYMLINK => {
                let request_id = read_u32(&packet[1..5]);
                Ok(encode_status(
                    request_id,
                    SSH_FX_OP_UNSUPPORTED,
                    "Not supported",
                ))
            }
            _ => {
                if packet.len() >= 5 {
                    let request_id = read_u32(&packet[1..5]);
                    Ok(encode_status(
                        request_id,
                        SSH_FX_BAD_MESSAGE,
                        "Unknown packet type",
                    ))
                } else {
                    Err("Invalid packet")
                }
            }
        }
    }

    fn handle_init(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        if packet.len() < 5 {
            return Err("INIT packet too short");
        }

        self.initialized = true;

        // Send VERSION response
        let mut response = Vec::new();
        response.push(SSH_FXP_VERSION);
        response.extend_from_slice(&SFTP_VERSION.to_be_bytes());

        Ok(response)
    }

    fn handle_open(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        let request_id = read_u32(&packet[1..5]);
        let mut pos = 5;

        // Read filename
        let (filename_bytes, new_pos) = read_string(packet, pos)?;
        let filename = String::from_utf8_lossy(filename_bytes).to_string();
        pos = new_pos;

        if pos + 4 > packet.len() {
            return Ok(encode_status(
                request_id,
                SSH_FX_BAD_MESSAGE,
                "Invalid OPEN packet",
            ));
        }

        let pflags = read_u32(&packet[pos..pos + 4]);
        pos += 4;

        // Skip attributes
        let _attrs_flags = if pos + 4 <= packet.len() {
            read_u32(&packet[pos..pos + 4])
        } else {
            0
        };

        let read_mode = (pflags & SSH_FXF_READ) != 0;
        let write_mode = (pflags & SSH_FXF_WRITE) != 0;
        let create = (pflags & SSH_FXF_CREAT) != 0;
        let truncate = (pflags & SSH_FXF_TRUNC) != 0;

        // Convert SFTP path to internal path
        let path = normalize_path(&filename);

        // ACL (2026-10-20): reads blocked only by explicit `deny` entries;
        // writes confined to the writable roots.  Gate at OPEN, not at
        // READ/WRITE: the handle created below is what those handlers trust.
        if read_mode && !sftp_read_permitted(&path) {
            return Ok(sftp_read_denied(request_id));
        }
        if (write_mode || create || truncate) && !sftp_write_permitted(&path) {
            return Ok(sftp_write_denied(request_id));
        }

        // Metadata answers existence; read_file_path requires a file-sized
        // output buffer and cannot be used as an empty-Vec existence probe.
        let exists = matches!(fs::stat_path(&path), Ok((fs::NodeType::File, _)));

        if !exists && !create {
            return Ok(encode_status(
                request_id,
                SSH_FX_NO_SUCH_FILE,
                "File not found",
            ));
        }

        // SSH_FXF_EXCL: the caller asked to create a file that must not
        // exist yet.
        if exists && create && (pflags & SSH_FXF_EXCL) != 0 {
            return Ok(encode_status(
                request_id,
                SSH_FX_FAILURE,
                "File already exists",
            ));
        }
        // A directory is not a file to open; without this an upload onto a
        // directory name replaced nothing and reported a write failure later.
        if matches!(fs::stat_path(&path), Ok((fs::NodeType::Directory, _))) {
            return Ok(encode_status(request_id, SSH_FX_FAILURE, "Is a directory"));
        }

        // The file must exist once the handle does: WRITE lands each chunk
        // in place and never creates.  Empty it for CREAT of a missing file
        // and for TRUNC of an existing one (2026-12-08: TRUNC without CREAT
        // used to keep the old bytes, and CREAT without TRUNC - a resumed
        // upload of a file that is not there yet - created nothing).
        if write_mode && ((create && !exists) || (truncate && exists)) {
            if fs::upsert_file_path(&path, &[]).is_err() {
                return Ok(encode_status(
                    request_id,
                    SSH_FX_FAILURE,
                    "Failed to create file",
                ));
            }
            // The truncate-create is itself a mutation (a pure open+trunc+
            // close with no WRITE chunks must still audit).
            sftp_audit_mutation(&path, false);
        }

        // Allocate handle
        let handle_id = self.allocate_handle(&path, false, read_mode, write_mode)?;

        Ok(encode_handle(request_id, handle_id))
    }

    fn handle_close(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        let request_id = read_u32(&packet[1..5]);
        let (handle_bytes, _) = read_string(packet, 5)?;

        if handle_bytes.len() != 4 {
            return Ok(encode_status(
                request_id,
                SSH_FX_BAD_MESSAGE,
                "Invalid handle",
            ));
        }

        let handle_id = read_u32(handle_bytes);

        if let Some(h) = self.find_handle_mut(handle_id) {
            h.active = false;
            // One audit row per uploaded file (2026-10-20 gap closure) —
            // per-chunk rows would flood the chain on a large transfer.
            if h.write_mode && h.wrote {
                sftp_audit_mutation(&h.path, false);
            }
            Ok(encode_status(request_id, SSH_FX_OK, "OK"))
        } else {
            Ok(encode_status(request_id, SSH_FX_FAILURE, "Invalid handle"))
        }
    }

    fn handle_read(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        let request_id = read_u32(&packet[1..5]);
        let (handle_bytes, mut pos) = read_string(packet, 5)?;

        if handle_bytes.len() != 4 {
            return Ok(encode_status(
                request_id,
                SSH_FX_BAD_MESSAGE,
                "Invalid handle",
            ));
        }

        let handle_id = read_u32(handle_bytes);

        if pos + 12 > packet.len() {
            return Ok(encode_status(
                request_id,
                SSH_FX_BAD_MESSAGE,
                "Invalid READ packet",
            ));
        }

        let offset = read_u64(&packet[pos..pos + 8]) as usize;
        pos += 8;
        let length = read_u32(&packet[pos..pos + 4]) as usize;

        let Some(handle) = self.find_handle(handle_id) else {
            return Ok(encode_status(request_id, SSH_FX_FAILURE, "Invalid handle"));
        };

        if !handle.read_mode {
            return Ok(encode_status(
                request_id,
                SSH_FX_PERMISSION_DENIED,
                "Not open for reading",
            ));
        }

        let path = handle.path.clone();

        // Read only the requested window. Besides avoiding a whole-file
        // allocation, the chunk API takes an actual output slice; the former
        // empty Vec made every nonempty download fail with BufferTooSmall.
        let mut data = alloc::vec![0u8; length.min(SFTP_READ_DATA_MAX)];
        match fs::read_file_chunk_path(&path, offset, &mut data) {
            Ok(0) => Ok(encode_status(request_id, SSH_FX_EOF, "EOF")),
            Ok(read) => {
                data.truncate(read);
                Ok(encode_data(request_id, &data))
            }
            Err(fs::FsError::NotFound) => Ok(encode_status(
                request_id,
                SSH_FX_NO_SUCH_FILE,
                "File not found",
            )),
            Err(_) => Ok(encode_status(request_id, SSH_FX_FAILURE, "Read failed")),
        }
    }

    fn handle_write(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        // Bound the wire-supplied offset before any resize.  `offset` is an
        // unbounded 8-byte field; without this cap a small WRITE packet with a
        // huge offset makes `file_data.resize(offset, …)` request a many-TB
        // allocation (infallible allocator → kernel abort), and `offset +
        // data.len()` can wrap `usize` → reversed-slice panic.
        const SFTP_MAX_FILE_BYTES: usize = 64 * 1024 * 1024;

        let request_id = read_u32(&packet[1..5]);
        let (handle_bytes, mut pos) = read_string(packet, 5)?;

        if handle_bytes.len() != 4 {
            return Ok(encode_status(
                request_id,
                SSH_FX_BAD_MESSAGE,
                "Invalid handle",
            ));
        }

        let handle_id = read_u32(handle_bytes);

        if pos + 12 > packet.len() {
            return Ok(encode_status(
                request_id,
                SSH_FX_BAD_MESSAGE,
                "Invalid WRITE packet",
            ));
        }

        let offset = read_u64(&packet[pos..pos + 8]) as usize;
        pos += 8;

        let (data, _) = read_string(packet, pos)?;

        let Some(handle) = self.find_handle_mut(handle_id) else {
            return Ok(encode_status(request_id, SSH_FX_FAILURE, "Invalid handle"));
        };

        if !handle.write_mode {
            return Ok(encode_status(
                request_id,
                SSH_FX_PERMISSION_DENIED,
                "Not open for writing",
            ));
        }

        let path = handle.path.clone();

        match offset.checked_add(data.len()) {
            Some(end) if end <= SFTP_MAX_FILE_BYTES => {}
            _ => {
                return Ok(encode_status(
                    request_id,
                    SSH_FX_FAILURE,
                    "Write offset/length out of range",
                ))
            }
        };

        // Write the chunk in place.  Until 2026-12-08 every WRITE read the
        // whole file, patched the copy and rewrote it: quadratic in the file
        // size (a 5 MiB upload rewrote about 400 MiB) and one whole-file
        // allocation per 32 KiB request.  EFS2's chunk write grows the file
        // and zero-fills a gap itself; the end is already bounded above.
        match fs::write_file_chunk_path(&path, offset, data) {
            Ok(written) if written == data.len() => {}
            Err(fs::FsError::NotFound) => {
                return Ok(encode_status(
                    request_id,
                    SSH_FX_NO_SUCH_FILE,
                    "File was removed",
                ))
            }
            _ => return Ok(encode_status(request_id, SSH_FX_FAILURE, "Write failed")),
        }
        // One audit row per uploaded FILE, not per chunk: mark the handle
        // and let handle_close emit it.
        if let Some(h) = self.find_handle_mut(handle_id) {
            h.wrote = true;
        }

        Ok(encode_status(request_id, SSH_FX_OK, "OK"))
    }

    // 2026-10-29 (IEC 62304 §5.5.2): packet handlers share the `handle_*(&mut self, packet)` dispatcher shape; this verb needs no session state.
    #[allow(clippy::unused_self)]
    fn handle_stat(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        let request_id = read_u32(&packet[1..5]);
        let (filename, _) = read_string(packet, 5)?;

        let path = normalize_path(&String::from_utf8_lossy(filename));

        match fs::stat_path(&path) {
            Ok((node_type, size)) => {
                let attrs = FileAttrs {
                    size,
                    uid: 0,
                    gid: 0,
                    permissions: if node_type == fs::NodeType::File {
                        0o644 | 0o100000 // S_IFREG
                    } else {
                        0o755 | 0o40000 // S_IFDIR
                    },
                    atime: 0,
                    mtime: 0,
                };
                Ok(encode_attrs(request_id, &attrs))
            }
            Err(_) => Ok(encode_status(request_id, SSH_FX_NO_SUCH_FILE, "Not found")),
        }
    }

    fn handle_fstat(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        let request_id = read_u32(&packet[1..5]);
        let (handle_bytes, _) = read_string(packet, 5)?;

        if handle_bytes.len() != 4 {
            return Ok(encode_status(
                request_id,
                SSH_FX_BAD_MESSAGE,
                "Invalid handle",
            ));
        }

        let handle_id = read_u32(handle_bytes);

        let Some(handle) = self.find_handle(handle_id) else {
            return Ok(encode_status(request_id, SSH_FX_FAILURE, "Invalid handle"));
        };

        let path = handle.path.clone();

        match fs::stat_path(&path) {
            Ok((node_type, size)) => {
                let attrs = FileAttrs {
                    size,
                    uid: 0,
                    gid: 0,
                    permissions: if node_type == fs::NodeType::File {
                        0o644 | 0o100000 // S_IFREG
                    } else {
                        0o755 | 0o40000 // S_IFDIR
                    },
                    atime: 0,
                    mtime: 0,
                };
                Ok(encode_attrs(request_id, &attrs))
            }
            Err(_) => Ok(encode_status(request_id, SSH_FX_NO_SUCH_FILE, "Not found")),
        }
    }

    fn handle_opendir(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        let request_id = read_u32(&packet[1..5]);
        let (filename, _) = read_string(packet, 5)?;

        let path = normalize_path(&String::from_utf8_lossy(filename));

        if !sftp_read_permitted(&path) {
            return Ok(sftp_read_denied(request_id));
        }

        // Check if directory exists
        if path != "/" && list_directory_path(&path).is_err() {
            return Ok(encode_status(
                request_id,
                SSH_FX_NO_SUCH_FILE,
                "Directory not found",
            ));
        }

        // Allocate directory handle
        let handle_id = self.allocate_handle(&path, true, true, false)?;

        Ok(encode_handle(request_id, handle_id))
    }

    fn handle_readdir(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        // Send up to 100 entries at a time
        const BATCH_SIZE: usize = 100;

        let request_id = read_u32(&packet[1..5]);
        let (handle_bytes, _) = read_string(packet, 5)?;

        if handle_bytes.len() != 4 {
            return Ok(encode_status(
                request_id,
                SSH_FX_BAD_MESSAGE,
                "Invalid handle",
            ));
        }

        let handle_id = read_u32(handle_bytes);

        let Some(handle) = self.find_handle_mut(handle_id) else {
            return Ok(encode_status(request_id, SSH_FX_FAILURE, "Invalid handle"));
        };

        if !handle.is_dir {
            return Ok(encode_status(
                request_id,
                SSH_FX_FAILURE,
                "Not a directory handle",
            ));
        }

        let path = handle.path.clone();
        let start_index = handle.dir_entries_sent;

        // List directory
        let Ok(entries) = list_directory_path(&path) else {
            return Ok(encode_status(
                request_id,
                SSH_FX_FAILURE,
                "Failed to list directory",
            ));
        };

        let end_index = (start_index + BATCH_SIZE).min(entries.len());

        if start_index >= entries.len() {
            return Ok(encode_status(request_id, SSH_FX_EOF, "EOF"));
        }

        let batch = &entries[start_index..end_index];

        // Update sent count
        if let Some(h) = self.find_handle_mut(handle_id) {
            h.dir_entries_sent = end_index;
        }

        Ok(encode_name_list(request_id, batch, &path))
    }

    // 2026-10-29 (IEC 62304 §5.5.2): packet handlers share the `handle_*(&mut self, packet)` dispatcher shape; this verb needs no session state.
    #[allow(clippy::unused_self)]
    fn handle_remove(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        let request_id = read_u32(&packet[1..5]);
        let (filename, _) = read_string(packet, 5)?;

        let path = normalize_path(&String::from_utf8_lossy(filename));

        if !sftp_write_permitted(&path) {
            return Ok(sftp_write_denied(request_id));
        }

        // REMOVE is for files; a directory goes through RMDIR.
        match fs::stat_path(&path) {
            Ok((fs::NodeType::File, _)) => {}
            Ok(_) => return Ok(encode_status(request_id, SSH_FX_FAILURE, "Not a file")),
            Err(_) => return Ok(encode_status(request_id, SSH_FX_NO_SUCH_FILE, "Not found")),
        }

        match fs::delete_path(&path) {
            Ok(()) => {
                sftp_audit_mutation(&path, true);
                Ok(encode_status(request_id, SSH_FX_OK, "OK"))
            }
            Err(_) => Ok(encode_status(
                request_id,
                SSH_FX_FAILURE,
                "Failed to remove",
            )),
        }
    }

    // 2026-10-29 (IEC 62304 §5.5.2): packet handlers share the `handle_*(&mut self, packet)` dispatcher shape; this verb needs no session state.
    #[allow(clippy::unused_self)]
    fn handle_mkdir(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        let request_id = read_u32(&packet[1..5]);
        let (filename, _) = read_string(packet, 5)?;

        let path = normalize_path(&String::from_utf8_lossy(filename));

        // Batch uploaders repeat `-mkdir` for every parent. An existing
        // directory is already the requested end state, so succeed without a
        // write or requiring write access to its parent (notably `/opt`).
        if matches!(fs::stat_path(&path), Ok((fs::NodeType::Directory, _))) {
            return Ok(encode_status(request_id, SSH_FX_OK, "OK"));
        }
        if !sftp_write_permitted(&path) {
            return Ok(sftp_write_denied(request_id));
        }

        match fs::create_dir_path(&path) {
            Ok(_) => {
                sftp_audit_mutation(&path, false);
                Ok(encode_status(request_id, SSH_FX_OK, "OK"))
            }
            Err(_) => Ok(encode_status(
                request_id,
                SSH_FX_FAILURE,
                "Failed to create directory",
            )),
        }
    }

    // 2026-10-29 (IEC 62304 §5.5.2): packet handlers share the `handle_*(&mut self, packet)` dispatcher shape; this verb needs no session state.
    #[allow(clippy::unused_self)]
    fn handle_rmdir(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        let request_id = read_u32(&packet[1..5]);
        let (filename, _) = read_string(packet, 5)?;

        let path = normalize_path(&String::from_utf8_lossy(filename));

        if !sftp_write_permitted(&path) {
            return Ok(sftp_write_denied(request_id));
        }

        // RMDIR is for directories, and only empty ones.
        match fs::stat_path(&path) {
            Ok((fs::NodeType::Directory, _)) => {}
            Ok(_) => return Ok(encode_status(request_id, SSH_FX_FAILURE, "Not a directory")),
            Err(_) => return Ok(encode_status(request_id, SSH_FX_NO_SUCH_FILE, "Not found")),
        }
        if !matches!(list_directory_path(&path), Ok(ref entries) if entries.is_empty()) {
            return Ok(encode_status(
                request_id,
                SSH_FX_FAILURE,
                "Directory not empty",
            ));
        }

        match fs::delete_path(&path) {
            Ok(()) => {
                sftp_audit_mutation(&path, true);
                Ok(encode_status(request_id, SSH_FX_OK, "OK"))
            }
            Err(_) => Ok(encode_status(
                request_id,
                SSH_FX_FAILURE,
                "Failed to remove directory",
            )),
        }
    }

    // 2026-10-29 (IEC 62304 §5.5.2): packet handlers share the `handle_*(&mut self, packet)` dispatcher shape; this verb needs no session state.
    #[allow(clippy::unused_self)]
    fn handle_realpath(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        let request_id = read_u32(&packet[1..5]);
        let (filename, _) = read_string(packet, 5)?;

        let path = normalize_path(&String::from_utf8_lossy(filename));

        // Return normalized path
        let mut response = Vec::new();
        response.push(SSH_FXP_NAME);
        response.extend_from_slice(&request_id.to_be_bytes());
        response.extend_from_slice(&1u32.to_be_bytes()); // count

        // Add filename
        let path_bytes = path.as_bytes();
        response.extend_from_slice(&(path_bytes.len() as u32).to_be_bytes());
        response.extend_from_slice(path_bytes);

        // Add longname (same as filename for simplicity)
        response.extend_from_slice(&(path_bytes.len() as u32).to_be_bytes());
        response.extend_from_slice(path_bytes);

        // Add dummy attrs
        response.extend_from_slice(&0u32.to_be_bytes()); // flags = 0

        Ok(response)
    }

    // 2026-10-29 (IEC 62304 §5.5.2): packet handlers share the `handle_*(&mut self, packet)` dispatcher shape; this verb needs no session state.
    #[allow(clippy::unused_self)]
    fn handle_rename(&mut self, packet: &[u8]) -> Result<Vec<u8>, &'static str> {
        let request_id = read_u32(&packet[1..5]);
        let (oldpath_bytes, pos) = read_string(packet, 5)?;
        let (newpath_bytes, _) = read_string(packet, pos)?;

        let oldpath = normalize_path(&String::from_utf8_lossy(oldpath_bytes));
        let newpath = normalize_path(&String::from_utf8_lossy(newpath_bytes));

        // A rename is a delete of the source AND a create of the
        // destination — both must be writable, otherwise `mv /etc/x
        // /var/x` would be a policy-free delete from the read-only area.
        if !sftp_write_permitted(&oldpath) || !sftp_write_permitted(&newpath) {
            return Ok(sftp_write_denied(request_id));
        }

        // Until 2026-12-08 this read the source into an EMPTY buffer
        // (`read_file_path` needs a file-sized one), so every rename of a
        // file with content failed "Source not found", and a directory could
        // not be renamed at all.  EFS2 renames a node in place - no copy, and
        // nothing between "destination written" and "source deleted".
        let source_is_dir = match fs::stat_path(&oldpath) {
            Ok((node_type, _)) => node_type == fs::NodeType::Directory,
            Err(_) => {
                return Ok(encode_status(
                    request_id,
                    SSH_FX_NO_SUCH_FILE,
                    "Source not found",
                ))
            }
        };
        // A directory carries its whole subtree, and ACL entries are path
        // prefixes: the gate above judged only the two names.  Moving a
        // directory that has an entry below it (a `deny` or `ro` folder
        // inside a writable one) would take those files out from under
        // their entry, and moving one onto a path with entries below it
        // would put files under rules they were never checked against.
        // Refuse both (commit security review, 2026-12-08).
        if source_is_dir && (acl_entry_below(&oldpath) || acl_entry_below(&newpath)) {
            crate::kernel::audit::audit_log(
                0,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "sftp_write",
                crate::kernel::audit::AuditResult::Denied,
                crate::kernel::audit_path::path_hash_if(false, &oldpath),
            );
            return Ok(encode_status(
                request_id,
                SSH_FX_PERMISSION_DENIED,
                "write policy: an access rule applies inside this directory (see `fs acl list`)",
            ));
        }
        // The shared rename gate (2026-12-13): the same rule as every other
        // rename site, although an SFTP session is never agent origin today.
        if !crate::kernel::fs_acl::rename_allowed(&oldpath, &newpath) {
            return Ok(encode_status(
                request_id,
                SSH_FX_PERMISSION_DENIED,
                "write policy: rename refused",
            ));
        }
        // SFTP v3 RENAME never replaces: an existing destination is an error.
        if fs::stat_path(&newpath).is_ok() {
            return Ok(encode_status(
                request_id,
                SSH_FX_FAILURE,
                "Destination already exists",
            ));
        }
        if fs::rename_path(&oldpath, &newpath).is_err() {
            return Ok(encode_status(request_id, SSH_FX_FAILURE, "Rename failed"));
        }
        // Both halves: the source name is gone, the destination is new.
        sftp_audit_mutation(&oldpath, true);
        sftp_audit_mutation(&newpath, false);

        Ok(encode_status(request_id, SSH_FX_OK, "OK"))
    }

    fn allocate_handle(
        &mut self,
        path: &str,
        is_dir: bool,
        read_mode: bool,
        write_mode: bool,
    ) -> Result<u32, &'static str> {
        let handle_id = self.next_handle_id;
        self.next_handle_id = self.next_handle_id.wrapping_add(1);

        for h in &mut self.handles {
            if !h.active {
                h.active = true;
                h.handle_id = handle_id;
                h.path = String::from(path);
                h.is_dir = is_dir;
                h.read_mode = read_mode;
                h.write_mode = write_mode;
                h.offset = 0;
                h.wrote = false;
                h.dir_entries_sent = 0;
                return Ok(handle_id);
            }
        }

        Err("Too many open handles")
    }

    fn find_handle(&self, handle_id: u32) -> Option<&FileHandle> {
        self.handles
            .iter()
            .find(|h| h.active && h.handle_id == handle_id)
    }

    fn find_handle_mut(&mut self, handle_id: u32) -> Option<&mut FileHandle> {
        self.handles
            .iter_mut()
            .find(|h| h.active && h.handle_id == handle_id)
    }
}

// ── Helper Functions ────────────────────────────────────────────────────────

/// Canonical absolute path for a client-supplied one: `.` and empty
/// segments (`//`, a trailing `/`) dropped, `..` resolved lexically and
/// held at the root.  This is what REALPATH must answer - OpenSSH builds
/// every later path from it, so `cd dir/` then `ls` used to ask for
/// `/dir//name` - and it means the ACL below sees the path the filesystem
/// will act on, never a spelling of it (2026-12-08).
fn normalize_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.trim().split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            name => parts.push(name),
        }
    }
    let mut out = String::new();
    for part in &parts {
        out.push('/');
        out.push_str(part);
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

/// True when an ACL entry or a kernel-only directory covers something
/// inside `dir` (a canonical path from `normalize_path`) that the check of
/// the name `dir` itself did not see: any entry below it, and the FOLDER
/// form of an entry on it.  A folder prefix `/a/b/` matches `/a/b/x` but
/// not the name `/a/b` (`fs_write_policy::effective_access`), so
/// `write_allowed("/a/b")` passes while every file inside is denied - the
/// first version of this check required a strictly longer prefix and let
/// exactly that directory be renamed (second security review, 2026-12-08).
fn acl_entry_below(dir: &str) -> bool {
    let mut base = String::from(dir.trim_end_matches('/'));
    base.push('/');
    crate::kernel::fs_acl::list()
        .iter()
        .any(|e| e.prefix.starts_with(base.as_str()))
        || crate::kernel::fs_write_policy::KERNEL_ONLY_WRITE_DIRS
            .iter()
            .any(|d| d.starts_with(base.as_str()))
}

/// Write-policy gate for the SFTP surface (2026-10-20, operator
/// directive): write-class operations (OPEN with write/create/truncate,
/// REMOVE, MKDIR, RMDIR, RENAME) are confined to the operator-writable
/// roots in `kernel::fs_write_policy`.  Since 2026-12-08 `normalize_path`
/// resolves `..` before this gate; the policy's own segment hygiene stays
/// as the second line.  A denial
/// logs `CapabilityDeny` (audit class shared with the console gate) and the
/// client gets `SSH_FX_PERMISSION_DENIED`, not a generic failure.
fn sftp_write_permitted(path: &str) -> bool {
    let ok = crate::kernel::fs_acl::write_allowed(path);
    if !ok {
        crate::kernel::audit::audit_log(
            0,
            crate::kernel::audit::AuditAction::CapabilityDeny,
            "sftp_write",
            crate::kernel::audit::AuditResult::Denied,
            crate::kernel::audit_path::path_hash_if(false, path),
        );
    }
    ok
}

fn sftp_write_denied(request_id: u32) -> Vec<u8> {
    encode_status(
        request_id,
        SSH_FX_PERMISSION_DENIED,
        "write policy: read-only area (see `fs acl list`)",
    )
}

/// Read-side ACL gate for the SFTP surface: only explicit `deny` entries
/// block a read.  Same audit class as the write gate, resource
/// `sftp_read`.
fn sftp_read_permitted(path: &str) -> bool {
    let ok = crate::kernel::fs_acl::read_allowed(path);
    if !ok {
        crate::kernel::audit::audit_log(
            0,
            crate::kernel::audit::AuditAction::CapabilityDeny,
            "sftp_read",
            crate::kernel::audit::AuditResult::Denied,
            crate::kernel::audit_path::path_hash_if(false, path),
        );
    }
    ok
}

fn sftp_read_denied(request_id: u32) -> Vec<u8> {
    encode_status(
        request_id,
        SSH_FX_PERMISSION_DENIED,
        "ACL: path is deny-listed (see `fs acl list`)",
    )
}

/// Audit a SUCCESSFUL SFTP mutation (2026-10-20, HIPAA §164.312(b) gap
/// closure): denials were already logged by the ACL gate; the successes
/// were not — an upload or delete left no row.  `delete` selects
/// `DataDelete`.
fn sftp_audit_mutation(path: &str, delete: bool) {
    crate::kernel::audit::audit_log(
        0,
        if delete {
            crate::kernel::audit::AuditAction::DataDelete
        } else {
            crate::kernel::audit::AuditAction::DataWrite
        },
        if delete { "sftp_delete" } else { "sftp_write" },
        crate::kernel::audit::AuditResult::Success,
        crate::kernel::audit_path::path_hash_if(false, path),
    );
}

fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ])
}

fn read_string(packet: &[u8], pos: usize) -> Result<(&[u8], usize), &'static str> {
    if pos + 4 > packet.len() {
        return Err("String length out of bounds");
    }

    let length = read_u32(&packet[pos..pos + 4]) as usize;
    let start = pos + 4;
    let end = start + length;

    if end > packet.len() {
        return Err("String data out of bounds");
    }

    Ok((&packet[start..end], end))
}

struct FileAttrs {
    size: u64,
    uid: u32,
    gid: u32,
    permissions: u32,
    atime: u32,
    mtime: u32,
}

fn encode_status(request_id: u32, status_code: u32, message: &str) -> Vec<u8> {
    let mut response = Vec::new();
    response.push(SSH_FXP_STATUS);
    response.extend_from_slice(&request_id.to_be_bytes());
    response.extend_from_slice(&status_code.to_be_bytes());

    let msg_bytes = message.as_bytes();
    response.extend_from_slice(&(msg_bytes.len() as u32).to_be_bytes());
    response.extend_from_slice(msg_bytes);

    // Empty language tag
    response.extend_from_slice(&0u32.to_be_bytes());

    response
}

fn encode_handle(request_id: u32, handle_id: u32) -> Vec<u8> {
    let mut response = Vec::new();
    response.push(SSH_FXP_HANDLE);
    response.extend_from_slice(&request_id.to_be_bytes());
    response.extend_from_slice(&4u32.to_be_bytes()); // handle length
    response.extend_from_slice(&handle_id.to_be_bytes());
    response
}

fn encode_data(request_id: u32, data: &[u8]) -> Vec<u8> {
    let mut response = Vec::new();
    response.push(SSH_FXP_DATA);
    response.extend_from_slice(&request_id.to_be_bytes());
    response.extend_from_slice(&(data.len() as u32).to_be_bytes());
    response.extend_from_slice(data);
    response
}

fn encode_attrs(request_id: u32, attrs: &FileAttrs) -> Vec<u8> {
    let mut response = Vec::new();
    response.push(SSH_FXP_ATTRS);
    response.extend_from_slice(&request_id.to_be_bytes());

    let flags =
        SSH_FILEXFER_ATTR_SIZE | SSH_FILEXFER_ATTR_PERMISSIONS | SSH_FILEXFER_ATTR_ACMODTIME;
    response.extend_from_slice(&flags.to_be_bytes());
    response.extend_from_slice(&attrs.size.to_be_bytes());
    response.extend_from_slice(&attrs.permissions.to_be_bytes());
    response.extend_from_slice(&attrs.atime.to_be_bytes());
    response.extend_from_slice(&attrs.mtime.to_be_bytes());

    response
}

fn encode_name_list(request_id: u32, entries: &[DirEntry], _base_path: &str) -> Vec<u8> {
    let mut response = Vec::new();
    response.push(SSH_FXP_NAME);
    response.extend_from_slice(&request_id.to_be_bytes());
    response.extend_from_slice(&(entries.len() as u32).to_be_bytes());

    for entry in entries {
        let name = entry.name.as_bytes();

        // Filename
        response.extend_from_slice(&(name.len() as u32).to_be_bytes());
        response.extend_from_slice(name);

        // Longname (format: -rwxr-xr-x 1 user group size date filename)
        let longname = if entry.is_directory {
            alloc::format!(
                "drwxr-xr-x    1 0        0            {} Jan  1 00:00 {}",
                entry.size,
                entry.name
            )
        } else {
            alloc::format!(
                "-rw-r--r--    1 0        0            {} Jan  1 00:00 {}",
                entry.size,
                entry.name
            )
        };
        let longname_bytes = longname.as_bytes();
        response.extend_from_slice(&(longname_bytes.len() as u32).to_be_bytes());
        response.extend_from_slice(longname_bytes);

        // Attrs
        let flags =
            SSH_FILEXFER_ATTR_SIZE | SSH_FILEXFER_ATTR_PERMISSIONS | SSH_FILEXFER_ATTR_ACMODTIME;
        response.extend_from_slice(&flags.to_be_bytes());
        response.extend_from_slice(&u64::from(entry.size).to_be_bytes());

        let permissions: u32 = if entry.is_directory {
            0o755 | 0o40000 // S_IFDIR
        } else {
            0o644 | 0o100000 // S_IFREG
        };
        response.extend_from_slice(&permissions.to_be_bytes());
        response.extend_from_slice(&0u32.to_be_bytes()); // atime
        response.extend_from_slice(&0u32.to_be_bytes()); // mtime
    }

    response
}

// ── Helper structs for directory listing ────────────────────────────────────

struct DirEntry {
    name: String,
    is_directory: bool,
    size: u32,
}

fn list_directory_path(path: &str) -> Result<Vec<DirEntry>, &'static str> {
    const MAX_ENTRIES: usize = 256;
    let mut entries = [fs::DirListEntry::empty(); MAX_ENTRIES];

    // Resolve path to inode
    let inode = match fs::resolve_path(path) {
        Ok(Some(inode)) => inode,
        Ok(None) => return Err("Path not found"),
        Err(_) => return Err("Failed to resolve path"),
    };

    // List directory
    let Ok(count) = fs::list_dir(inode, &mut entries) else {
        return Err("Failed to list directory");
    };

    // Convert to DirEntry
    let mut result = Vec::new();
    for item in entries.iter().take(count) {
        let entry = item;
        let name_bytes = &entry.name[..entry.name_len as usize];
        let name = String::from_utf8_lossy(name_bytes).to_string();

        let is_directory = matches!(entry.node_type, fs::NodeType::Directory);

        // Get file size
        let size = if is_directory {
            0
        } else {
            match fs::stat_path(&format!("{}/{}", path.trim_end_matches('/'), name)) {
                // EFS2 sizes are u64; the SFTP dirent attr here is u32 —
                // saturate rather than truncate.
                Ok((_, size)) => u32::try_from(size).unwrap_or(u32::MAX),
                Err(_) => 0,
            }
        };

        result.push(DirEntry {
            name,
            is_directory,
            size,
        });
    }

    Ok(result)
}
