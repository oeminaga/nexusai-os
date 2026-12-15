//! Common kernel error type.
//!
//! Each subsystem keeps its own detailed error enum for internal use.
//! [`KernelError`] provides a unified type for cross-module error propagation
//! and for surfacing errors at public API boundaries.

/// Unified kernel error type.
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum KernelError {
    /// Filesystem-layer error, with the underlying [`crate::kernel::fs::FsError`].
    Fs(crate::kernel::fs::FsError),
    /// OTA subsystem error.
    Ota,
    /// Network stack error.
    Net,
    /// Security / key-trust error.
    Security,
    /// Resource exhausted (buffer full, no space left, quota exceeded).
    ResourceExhausted,
    /// Invalid argument supplied by caller.
    InvalidArg,
    /// Operation not supported on this platform or build configuration.
    Unsupported,
    /// Internal kernel logic error — should not occur in production.
    Internal,
}

impl From<crate::kernel::fs::FsError> for KernelError {
    fn from(e: crate::kernel::fs::FsError) -> Self {
        KernelError::Fs(e)
    }
}
