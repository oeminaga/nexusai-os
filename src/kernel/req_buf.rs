//! Releasing the front of a request buffer (2026-12-23).  Pure leaf.

/// Drop the first `n` of the `len` bytes in use, move the rest to the front
/// and return the new length.  What the move leaves behind is zeroed: a
/// request can carry an access token, and a copy past the new length would
/// stay in memory until the connection closed.
pub fn release_front(buf: &mut [u8], len: usize, n: usize) -> usize {
    let len = len.min(buf.len());
    let n = n.min(len);
    let kept = len - n;
    buf.copy_within(n..len, 0);
    if let Some(rest) = buf.get_mut(kept..len) {
        rest.fill(0);
    }
    kept
}
