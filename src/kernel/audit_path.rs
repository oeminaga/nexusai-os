//! The path of a file in an audit row (2026-12-24).
//!
//! A row holds a hash of the path, and a name can be guessed from the hash of a
//! path that holds it.  So there is none when the line that is worked on names
//! a patient, or when the path does: a relative path in a folder named after
//! the patient stands in an ordinary line.  The row itself stays, with 0.

/// For a row that is written while its line is worked on; `path` resolved.
#[must_use]
pub fn path_hash(path: &str) -> u32 {
    path_hash_if(crate::kernel::private_line::active(), path)
}

/// For a job that goes on after its line: `private` = what the line was.  For
/// SFTP and the USB drive `false`: they run beside the line, and their rows are
/// not to lose the hash because of it.
#[must_use]
pub fn path_hash_if(private: bool, path: &str) -> u32 {
    if private || is_private(path.as_bytes()) {
        0
    } else {
        crate::kernel::crypto::crc32(path.as_bytes())
    }
}

/// The one rule for a line that names a patient (`med_ask::names_patient`),
/// while the agent may have to do with patients.
#[must_use]
pub fn is_private(line: &[u8]) -> bool {
    #[cfg(feature = "medical-remote")]
    return crate::kernel::med_ask_svc::is_private(line);
    #[cfg(not(feature = "medical-remote"))]
    {
        let _ = line;
        false
    }
}
