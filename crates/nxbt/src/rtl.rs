//! Realtek controller patch: file parsing and the download conversation.
//!
//! A Realtek Bluetooth controller runs ROM code until the host sends it a
//! patch after every power-up; without it the radio does not work
//! properly.  This is this project's reading of the Linux driver
//! `drivers/bluetooth/btrtl.c` (GPL-2.0, Realtek / Daniel Drake and
//! others): the two container formats ("Realtech" and "RTBTCore"), the
//! project-id trailer, the vendor commands and the fragment numbering.
//! NEVER run against a controller; the file parser is checked against the
//! real `rtl_bt/rtl8852bu_fw.bin` when a test is given it (`RTL_BT_FW`).
//!
//! The command order and every byte were compared on 2026-12-19 with
//! mainline `btrtl.c` at commit 01501348 (notes in `research_notes/Orange
//! Pi 5 Plus Bluetooth USB facts/btrtl_rtl8852b_download.md`):
//!   1. `61 fc 05 10 38 04 28 80`  chip sub-version register (3-byte reply)
//!   2. Read Local Version, matched against the ROM's version
//!   3. only when that does not match: `66 fc 00` with NO reply, 200 ms, then 1 and 2 once more
//!   4. `6d fc 00`  ROM version
//!   5. `61 fc 05 10 a4 ad 00 b0`  key id (`SEC_PROJ`)
//!   6. `20 fc ..` fragments
//!   7. Read Local Version.
//!
//! The third `SEC_PROJ` byte is 0xAD in Linux since v6.18 and was 0x0D in
//! v6.6..v6.12; the commit does not say why and no text says which one the
//! 8852B wants.  The new one is tried first, the old one when the chip
//! refuses it, and when both are refused the key id counts as 0 (no key
//! programmed) - the shipped 8852B file has no key-bound section, so the
//! value cannot change what is sent.  `key_read` says which case it was.
//!
//! Only the RTL8852B (the Bluetooth half of the RTL8852BE / BU modules) is
//! known here.  A configuration file (`*_config.bin`) is optional for this
//! chip and none is appended.

use crate::{le16, W};

pub const OP_READ_LOCAL_VERSION: u16 = 0x1001;
pub const OP_DOWNLOAD: u16 = 0xFC20;
pub const OP_READ_REG16: u16 = 0xFC61;
pub const OP_DROP_FW: u16 = 0xFC66;
pub const OP_READ_ROM_VERSION: u16 = 0xFC6D;
/// Key-id register read, Linux >= v6.18 (see the module text).
pub const SEC_PROJ: [u8; 5] = [0x10, 0xA4, 0xAD, 0x00, 0xB0];
/// The same read as Linux v6.6..v6.12 sent it.
pub const SEC_PROJ_OLD: [u8; 5] = [0x10, 0xA4, 0x0D, 0x00, 0xB0];
/// Chip sub-version register read: the first command of the conversation.
pub const CHIP_SUBVER: [u8; 5] = [0x10, 0x38, 0x04, 0x28, 0x80];

/// How the key id was obtained.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KeyRead {
    NotYet,
    /// Answered the current command.
    New,
    /// Refused the current command, answered the older one.
    Old,
    /// Refused both: the key id counts as 0.
    Refused,
}

pub const FRAG_LEN: usize = 252;
const EXT_SIG: [u8; 4] = [0x51, 0x04, 0xFD, 0x77];
const MAX_PARTS: usize = 16;
/// lmp_subver, hci_rev, hci_ver of the RTL8852B ROM.
const ROM_8852B: (u16, u16, u8) = (0x8852, 0x000B, 0x0B);
const PROJECT_8852B: u8 = 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RtlError {
    /// Neither container signature.
    NotAPatch,
    Truncated,
    /// No project id in the trailer, or not this chip's.
    WrongProject,
    /// No part of the file is for this ROM version.
    NoPatchForRom,
    TooManyParts,
    /// The controller is not a ROM-state RTL8852B, even after it was asked
    /// to drop a patch it was running.
    UnknownChip,
    /// A vendor command was refused (status) or answered in a wrong form.
    Refused(u16, u8),
}

fn le32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// The pieces of the file that make up the patch for one chip, in the
/// order they are sent.
#[derive(Clone, Copy, Debug)]
pub struct Patch<'a> {
    file: &'a [u8],
    parts: [(u32, u32); MAX_PARTS],
    n: usize,
    /// "Realtech" files: the last four bytes are replaced by the version.
    tail: Option<[u8; 4]>,
    total: usize,
    pub fw_version: u32,
}

/// The project id in the trailer: instructions read backwards from the
/// extension signature, `(opcode, length, data...)`.
fn project_id(file: &[u8], floor: usize) -> Option<u8> {
    let mut p = file.len().checked_sub(4)?;
    if file[p..] != EXT_SIG {
        return None;
    }
    while p >= floor + 3 {
        let (opcode, length, data) = (file[p - 1], file[p - 2], file[p - 3]);
        p -= 3;
        if opcode == 0xFF || length == 0 {
            return None;
        }
        if opcode == 0 && length == 1 {
            return Some(data);
        }
        p = p.checked_sub(length as usize)?;
    }
    None
}

/// Choose the patch for a chip with this ROM version and key id.
pub fn parse(file: &[u8], rom_version: u8, key_id: u8) -> Result<Patch<'_>, RtlError> {
    let v2 = file.starts_with(b"RTBTCore");
    if !v2 && !file.starts_with(b"Realtech") {
        return Err(RtlError::NotAPatch);
    }
    let hdr = if v2 { 20 } else { 14 };
    if file.len() < hdr + 7 {
        return Err(RtlError::Truncated);
    }
    if project_id(file, hdr) != Some(PROJECT_8852B) {
        return Err(RtlError::WrongProject);
    }
    let eco = rom_version.wrapping_add(1);
    let mut out = Patch {
        file,
        parts: [(0, 0); MAX_PARTS],
        n: 0,
        tail: None,
        total: 0,
        fw_version: 0,
    };

    if !v2 {
        out.fw_version = le32(file, 8).ok_or(RtlError::Truncated)?;
        let num = le16(file, 12).ok_or(RtlError::Truncated)? as usize;
        // Three tables after the header: chip id (2), length (2), offset (4).
        for i in 0..num {
            let chip = le16(file, 14 + 2 * i).ok_or(RtlError::Truncated)?;
            if chip != eco as u16 {
                continue;
            }
            let len = le16(file, 14 + 2 * num + 2 * i).ok_or(RtlError::Truncated)? as u32;
            let off = le32(file, 14 + 4 * num + 4 * i).ok_or(RtlError::Truncated)?;
            if len < 4 || file.get(off as usize..(off + len) as usize).is_none() {
                return Err(RtlError::Truncated);
            }
            out.parts[0] = (off, len - 4);
            out.n = 1;
            out.tail = Some(out.fw_version.to_le_bytes());
            out.total = len as usize;
            return Ok(out);
        }
        return Err(RtlError::NoPatchForRom);
    }

    out.fw_version = le32(file, 8).ok_or(RtlError::Truncated)?;
    let sections = le32(file, 16).ok_or(RtlError::Truncated)?;
    // The 7-byte tail (project id + signature) is not section data.
    let body = &file[..file.len() - 7];
    let mut prio = [0u8; MAX_PARTS];
    let mut at = hdr;
    for _ in 0..sections {
        let opcode = le32(body, at).ok_or(RtlError::Truncated)?;
        let len = le32(body, at + 4).ok_or(RtlError::Truncated)? as usize;
        let end = at
            .checked_add(8 + len)
            .filter(|&e| e <= body.len())
            .ok_or(RtlError::Truncated)?;
        // 1 = code snippets, 2 = dummy header, 3 = security header (only
        // for a chip with a key programmed).
        let wanted = matches!(opcode, 1 | 2) || (opcode == 3 && key_id != 0);
        if wanted {
            let num = le16(body, at + 8).ok_or(RtlError::Truncated)?;
            let mut s = at + 12;
            for _ in 0..num {
                let slen = le32(body, s + 4).ok_or(RtlError::Truncated)? as usize;
                let data = s + 8;
                if data.checked_add(slen).filter(|&e| e <= end).is_none() {
                    return Err(RtlError::Truncated);
                }
                let (e, p, k) = (body[s], body[s + 1], body[s + 2]);
                s = data + slen;
                if e != eco || (opcode == 3 && k != key_id) {
                    continue;
                }
                if out.n == MAX_PARTS {
                    return Err(RtlError::TooManyParts);
                }
                // Ascending priority; a later equal one goes first (the
                // Linux list insert).
                let mut pos = 0;
                while pos < out.n && prio[pos] < p {
                    pos += 1;
                }
                out.parts.copy_within(pos..out.n, pos + 1);
                prio.copy_within(pos..out.n, pos + 1);
                out.parts[pos] = (data as u32, slen as u32);
                prio[pos] = p;
                out.n += 1;
                out.total += slen;
            }
        }
        at = end;
    }
    if out.total == 0 {
        return Err(RtlError::NoPatchForRom);
    }
    Ok(out)
}

impl<'a> Patch<'a> {
    pub fn len(&self) -> usize {
        self.total
    }
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    /// Copy `out.len()` bytes of the patch starting at `pos`.
    pub fn read(&self, mut pos: usize, out: &mut [u8]) {
        let mut done = 0;
        let mut base = 0usize;
        let tail = self.tail.unwrap_or([0; 4]);
        let tail_len = if self.tail.is_some() { 4 } else { 0 };
        for &(off, len) in self.parts[..self.n].iter() {
            let len = len as usize;
            while done < out.len() && pos >= base && pos < base + len {
                out[done] = self.file[off as usize + (pos - base)];
                done += 1;
                pos += 1;
            }
            base += len;
        }
        while done < out.len() && pos >= base && pos < base + tail_len {
            out[done] = tail[pos - base];
            done += 1;
            pos += 1;
        }
    }

    /// Fragments the download takes (the last one may be empty, as Linux
    /// sends it).
    pub fn fragments(&self) -> usize {
        self.total / FRAG_LEN + 1
    }
}

/// What the loader wants next.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    /// Send the command in the buffer (this many bytes) and feed the
    /// Command Complete back.
    Send(usize),
    /// Send the command in the buffer; it has NO answer.  Call `resume`
    /// 200 ms later.
    SendThenWait(usize),
    /// Patched; the controller now needs HCI Reset (the host's bring-up).
    Done,
    Failed(RtlError),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum St {
    Subver { dropped: bool },
    Version { dropped: bool },
    Dropping,
    Rom,
    Key { old: bool },
    Frag,
    Check,
    End,
}

/// The download conversation, one command at a time.
pub struct Loader<'a> {
    fw: &'a [u8],
    st: St,
    patch: Option<Patch<'a>>,
    i: usize,
    j: u8,
    pub rom_version: u8,
    pub key_id: u8,
    pub key_read: KeyRead,
    /// (hci_rev, lmp_subver) read back after the download.
    pub running: (u16, u16),
}

pub type CmdBuf = [u8; 3 + 1 + FRAG_LEN];

impl<'a> Loader<'a> {
    pub fn new(fw: &'a [u8]) -> Self {
        Self {
            fw,
            st: St::End,
            patch: None,
            i: 0,
            j: 0,
            rom_version: 0,
            key_id: 0,
            key_read: KeyRead::NotYet,
            running: (0, 0),
        }
    }

    pub fn progress(&self) -> (usize, usize) {
        (self.i, self.patch.map_or(0, |p| p.fragments()))
    }

    fn cmd(out: &mut CmdBuf, opcode: u16, params: &[u8]) -> Step {
        let mut w = W::<{ 3 + 1 + FRAG_LEN }>::new();
        w.u16(opcode).u8(params.len() as u8).put(params);
        *out = w.b;
        Step::Send(w.n)
    }

    /// First command: the chip sub-version read.
    pub fn start(&mut self, out: &mut CmdBuf) -> Step {
        self.st = St::Subver { dropped: false };
        self.i = 0;
        self.j = 0;
        self.key_read = KeyRead::NotYet;
        Self::cmd(out, OP_READ_REG16, &CHIP_SUBVER)
    }

    fn load(&mut self, out: &mut CmdBuf) -> Step {
        match parse(self.fw, self.rom_version, self.key_id) {
            Ok(p) => self.patch = Some(p),
            Err(e) => return Step::Failed(e),
        }
        self.st = St::Frag;
        self.fragment(out)
    }

    /// 200 ms after `SendThenWait`.
    pub fn resume(&mut self, out: &mut CmdBuf) -> Step {
        if self.st != St::Dropping {
            return Step::Failed(RtlError::UnknownChip);
        }
        self.st = St::Subver { dropped: true };
        Self::cmd(out, OP_READ_REG16, &CHIP_SUBVER)
    }

    fn fragment(&mut self, out: &mut CmdBuf) -> Step {
        let Some(p) = self.patch else {
            return Step::Failed(RtlError::NoPatchForRom);
        };
        let last = self.i + 1 == p.fragments();
        let n = if last { p.len() % FRAG_LEN } else { FRAG_LEN };
        // Index 0, 1 .. 0x7F, then 1 .. 0x7F again; bit 7 marks the end.
        let mut index = self.j;
        self.j = if self.j == 0x7F { 1 } else { self.j + 1 };
        if last {
            index |= 0x80;
        }
        let mut params = [0u8; 1 + FRAG_LEN];
        params[0] = index;
        p.read(self.i * FRAG_LEN, &mut params[1..1 + n]);
        Self::cmd(out, OP_DOWNLOAD, &params[..1 + n])
    }

    /// The Command Complete of the command last sent: its opcode and
    /// return parameters (status first).
    pub fn on_complete(&mut self, opcode: u16, ret: &[u8], out: &mut CmdBuf) -> Step {
        let status = ret.first().copied().unwrap_or(0xFF);
        let refused = Step::Failed(RtlError::Refused(opcode, status));
        match (self.st, opcode) {
            (St::Subver { dropped }, OP_READ_REG16) => {
                // Linux gives up when this read fails; the value itself
                // only tells an 8822E apart and is not used here.
                if status != 0 || ret.len() != 3 {
                    return refused;
                }
                self.st = St::Version { dropped };
                Self::cmd(out, OP_READ_LOCAL_VERSION, &[])
            }
            (St::Version { dropped }, OP_READ_LOCAL_VERSION) => {
                let (Some(hci_rev), Some(subver), 0) = (le16(ret, 2), le16(ret, 7), status) else {
                    return refused;
                };
                if (subver, hci_rev, ret[1]) == ROM_8852B {
                    self.st = St::Rom;
                    return Self::cmd(out, OP_READ_ROM_VERSION, &[]);
                }
                if dropped {
                    return Step::Failed(RtlError::UnknownChip);
                }
                // A controller that kept its patch over our reboot reports
                // the patch's version: ask it to fall back to ROM.
                self.st = St::Dropping;
                match Self::cmd(out, OP_DROP_FW, &[]) {
                    Step::Send(n) => Step::SendThenWait(n),
                    s => s,
                }
            }
            (St::Rom, OP_READ_ROM_VERSION) => {
                if status != 0 || ret.len() != 2 {
                    return refused;
                }
                self.rom_version = ret[1];
                self.st = St::Key { old: false };
                Self::cmd(out, OP_READ_REG16, &SEC_PROJ)
            }
            (St::Key { old }, OP_READ_REG16) => {
                if status == 0 && ret.len() == 3 {
                    self.key_id = ret[1];
                    self.key_read = if old { KeyRead::Old } else { KeyRead::New };
                    return self.load(out);
                }
                if !old {
                    self.st = St::Key { old: true };
                    return Self::cmd(out, OP_READ_REG16, &SEC_PROJ_OLD);
                }
                self.key_id = 0;
                self.key_read = KeyRead::Refused;
                self.load(out)
            }
            (St::Frag, OP_DOWNLOAD) => {
                if status != 0 || ret.len() != 2 {
                    return refused;
                }
                self.i += 1;
                if self.i < self.patch.map_or(0, |p| p.fragments()) {
                    return self.fragment(out);
                }
                self.st = St::Check;
                Self::cmd(out, OP_READ_LOCAL_VERSION, &[])
            }
            (St::Check, OP_READ_LOCAL_VERSION) => {
                self.running = (le16(ret, 2).unwrap_or(0), le16(ret, 7).unwrap_or(0));
                self.st = St::End;
                Step::Done
            }
            _ => refused,
        }
    }
}
