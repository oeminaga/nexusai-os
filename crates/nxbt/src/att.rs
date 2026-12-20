//! Attribute Protocol constants (Core 5.3 Vol 3 Part F).

pub const CID: u16 = 0x0004;

pub mod op {
    pub const ERROR_RSP: u8 = 0x01;
    pub const MTU_REQ: u8 = 0x02;
    pub const MTU_RSP: u8 = 0x03;
    pub const FIND_INFO_REQ: u8 = 0x04;
    pub const FIND_INFO_RSP: u8 = 0x05;
    pub const READ_TYPE_REQ: u8 = 0x08;
    pub const READ_TYPE_RSP: u8 = 0x09;
    pub const READ_REQ: u8 = 0x0A;
    pub const READ_RSP: u8 = 0x0B;
    pub const READ_BLOB_REQ: u8 = 0x0C;
    pub const READ_BLOB_RSP: u8 = 0x0D;
    pub const READ_GROUP_REQ: u8 = 0x10;
    pub const READ_GROUP_RSP: u8 = 0x11;
    pub const WRITE_REQ: u8 = 0x12;
    pub const WRITE_RSP: u8 = 0x13;
    pub const PREP_WRITE_REQ: u8 = 0x16;
    pub const PREP_WRITE_RSP: u8 = 0x17;
    pub const EXEC_WRITE_REQ: u8 = 0x18;
    pub const EXEC_WRITE_RSP: u8 = 0x19;
    pub const NOTIFY: u8 = 0x1B;
    pub const INDICATE: u8 = 0x1D;
    pub const CONFIRM: u8 = 0x1E;
    pub const WRITE_CMD: u8 = 0x52;
}

pub mod err {
    pub const INVALID_HANDLE: u8 = 0x01;
    pub const READ_NOT_PERMITTED: u8 = 0x02;
    pub const WRITE_NOT_PERMITTED: u8 = 0x03;
    pub const INSUFFICIENT_AUTHENTICATION: u8 = 0x05;
    pub const REQUEST_NOT_SUPPORTED: u8 = 0x06;
    pub const INVALID_OFFSET: u8 = 0x07;
    pub const ATTRIBUTE_NOT_FOUND: u8 = 0x0A;
    pub const ATTRIBUTE_NOT_LONG: u8 = 0x0B;
    pub const INSUFFICIENT_ENCRYPTION: u8 = 0x0F;
    /// Not an ATT code: the peer did not answer in 30 s.
    pub const TIMEOUT: u8 = 0xFF;
    /// Not an ATT code: the answer did not have the form the request asks for.
    pub const MALFORMED: u8 = 0xFE;
}

pub mod uuid {
    pub const PRIMARY_SERVICE: u16 = 0x2800;
    pub const CHARACTERISTIC: u16 = 0x2803;
    pub const CCCD: u16 = 0x2902;
    pub const DEVICE_NAME: u16 = 0x2A00;
}

/// Characteristic property bits.
pub mod prop {
    pub const READ: u8 = 0x02;
    pub const WRITE_NO_RSP: u8 = 0x04;
    pub const WRITE: u8 = 0x08;
    pub const NOTIFY: u8 = 0x10;
    pub const INDICATE: u8 = 0x20;
}

/// One field of advertising data: `(type, bytes)` items, bounded.
pub struct AdIter<'a>(pub &'a [u8]);

impl<'a> Iterator for AdIter<'a> {
    type Item = (u8, &'a [u8]);
    fn next(&mut self) -> Option<Self::Item> {
        let len = *self.0.first()? as usize;
        if len == 0 || self.0.len() < 1 + len {
            return None;
        }
        let ty = self.0[1];
        let body = &self.0[2..1 + len];
        self.0 = &self.0[1 + len..];
        Some((ty, body))
    }
}

/// The local name in advertising data (complete 0x09, else shortened 0x08).
pub fn adv_name(data: &[u8]) -> Option<&[u8]> {
    let mut short = None;
    for (ty, body) in AdIter(data) {
        match ty {
            0x09 => return Some(body),
            0x08 => short = Some(body),
            _ => {}
        }
    }
    short
}
