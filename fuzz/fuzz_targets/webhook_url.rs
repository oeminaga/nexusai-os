#![no_main]
use libfuzzer_sys::fuzz_target;

fn validate_webhook_url(s: &[u8]) -> bool {
    if s.is_empty() || s.len() > 2048 { return false; }
    for &b in s {
        if b == b'\r' || b == b'\n' || b == 0 { return false; }
    }
    let prefix = b"https://";
    if !s.starts_with(prefix) { return false; }
    // Hostname must be non-empty
    let rest = &s[prefix.len()..];
    let host_end = rest.iter().position(|&b| b == b'/' || b == b'?' || b == b'#').unwrap_or(rest.len());
    host_end > 0
}

fuzz_target!(|data: &[u8]| {
    let _ = validate_webhook_url(data);
});
