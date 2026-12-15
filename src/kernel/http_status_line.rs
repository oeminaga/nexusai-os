//! HTTP/1.x status-line parser — pure leaf (Task 2 review M7, 2026-11-26).
//!
//! `https_client` used to compute `raw[i] - b'0'` on the three status bytes
//! without checking them; a non-digit byte underflowed `u8`, which panics
//! under overflow checks (panic = abort -> board reset).  Every HTTPS caller
//! reaches this, and since Plan D the pinned certificate service does on a
//! schedule.  A status that is not exactly three ASCII digits after
//! `HTTP/1.x ` is a malformed response (`CloudClientError::ParseError`).
//! Host-tested in `tests/real_modules.rs` (`http_status_line_tests`).

/// The status code of `raw` (`HTTP/1.0` or `HTTP/1.1`, a space, three
/// digits), or `None` when it is not one.
pub fn parse_status(raw: &[u8]) -> Option<u16> {
    if raw.len() < 12 || !raw.starts_with(b"HTTP/1.") || raw[8] != b' ' {
        return None;
    }
    let digits = raw.get(9..12)?;
    let mut status = 0u16;
    for &byte in digits {
        if !byte.is_ascii_digit() {
            return None;
        }
        status = status * 10 + u16::from(byte - b'0');
    }
    Some(status)
}

/// A `Content-Length` header value (Task 3 review m7, 2026-11-26).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentLength {
    /// No digits after the header name: no usable length.
    Absent,
    Value(usize),
    /// More digits than fit a `usize` — a malformed response.  The old
    /// `n * 10 + d` overflowed here (panic under overflow checks, i.e. a
    /// board reset) on a header any HTTPS server could send.
    Overflow,
}

/// Parse the value that follows `Content-Length:` (optional spaces/tabs,
/// then ASCII digits; parsing stops at the first non-digit, as before).
pub fn parse_content_length(after_name: &[u8]) -> ContentLength {
    let mut n = 0usize;
    let mut found = false;
    for &b in after_name.iter().skip_while(|&&b| b == b' ' || b == b'\t') {
        if !b.is_ascii_digit() {
            break;
        }
        let Some(next) = n
            .checked_mul(10)
            .and_then(|n| n.checked_add(usize::from(b - b'0')))
        else {
            return ContentLength::Overflow;
        };
        n = next;
        found = true;
    }
    if found {
        ContentLength::Value(n)
    } else {
        ContentLength::Absent
    }
}

// ── Response completeness (2026-11-26, cert-sync review I-C) ────────────────
//
// `https_client` used to break its receive loop on "Content-Length reached
// OR TCP closed" (and the same for chunked) and then returned whatever body
// it had as success.  A TCP FIN, an idle timeout, or (before the TLS fix in
// the same round) 7 injected plaintext bytes after part of a body therefore
// gave `llm_remote` / `weather` / `web_search` / `cloud_storage` a silently
// truncated body.  The rule now:
//   * a `Content-Length` body is complete only when that many bytes arrived;
//   * a chunked body only when its terminating zero chunk arrived;
//   * a body delimited by connection close only after an AUTHENTICATED
//     close_notify — a bare TCP close cannot tell the end from a cut;
//   * a status that never carries a body (1xx, 204, 304, RFC 9110 §6.4.1)
//     and the answer to HEAD are complete with no body bytes.
// How the transport ended does not matter when the framing says the body is
// complete: many servers close TCP without close_notify after a complete
// response, and that stays accepted.

/// How the response body is delimited (RFC 9112 §6.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BodyFraming {
    /// No body by status or method (1xx / 204 / 304 / HEAD).
    None,
    ContentLength(usize),
    /// `Transfer-Encoding: chunked`; `complete` = the zero chunk and its
    /// trailer arrived.
    Chunked {
        complete: bool,
    },
    /// Neither header: the body runs to the end of the connection.
    UntilClose,
}

/// How the receive loop ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamEnd {
    /// Still open (the framing completed, an idle limit or a deadline).
    Open,
    /// The TCP connection closed without a TLS `close_notify`.
    TcpClosed,
    /// An authenticated TLS `close_notify` arrived.
    CloseNotify,
}

/// Framing of a response with `status` to a request with `method`.
pub fn body_framing(
    method: &[u8],
    status: u16,
    content_length: Option<usize>,
    chunked: bool,
    chunked_complete: bool,
) -> BodyFraming {
    if method.eq_ignore_ascii_case(b"HEAD") || status / 100 == 1 || status == 204 || status == 304 {
        BodyFraming::None
    } else if chunked {
        // RFC 9112 §6.3: Transfer-Encoding overrides Content-Length.
        BodyFraming::Chunked {
            complete: chunked_complete,
        }
    } else if let Some(n) = content_length {
        BodyFraming::ContentLength(n)
    } else {
        BodyFraming::UntilClose
    }
}

/// Whether a body of `body_len` bytes under `framing` is the whole body.
pub fn body_complete(framing: BodyFraming, body_len: usize, end: StreamEnd) -> bool {
    match framing {
        BodyFraming::None => true,
        BodyFraming::ContentLength(n) => body_len >= n,
        BodyFraming::Chunked { complete } => complete,
        BodyFraming::UntilClose => end == StreamEnd::CloseNotify,
    }
}

// ── Header lookup and framing headers (2026-11-26, Plan D fix3 review m-1) ──
//
// `https_client` found `Content-Length:` / `Transfer-Encoding:` by a
// substring search over the whole header block, so `X-Original-Content-
// Length:` matched and "chunked" anywhere after `Transfer-Encoding:` (even
// on a later header line) counted; and its receive loop tested the
// Content-Length first, so a response carrying BOTH headers waited for CL
// bytes, never advanced the chunked cursor and ended as a 2xx `Truncated`
// although RFC 9112 §6.3 says Transfer-Encoding wins.  Since completeness
// trusts these answers, the lookup is now by header NAME at line start.

/// The value of the first header line named `name` (ASCII case-insensitive,
/// the name must be followed directly by `:`), leading blanks and the line
/// end stripped.  `block` is the header block, status line included (it is
/// skipped); lines end in CRLF (a bare LF is accepted too).
pub fn header_value<'a>(block: &'a [u8], name: &'a [u8]) -> Option<&'a [u8]> {
    header_values(block, name).next()
}

/// Every header line named `name`, in order (see [`header_value`]).
pub fn header_values<'a>(block: &'a [u8], name: &'a [u8]) -> impl Iterator<Item = &'a [u8]> + 'a {
    block
        .split(|&b| b == b'\n')
        .skip(1) // the status line
        .take_while(|line| !line.is_empty() && *line != b"\r")
        .filter_map(move |line| {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let (head, rest) = (line.get(..name.len())?, line.get(name.len()..)?);
            if !head.eq_ignore_ascii_case(name) || rest.first() != Some(&b':') {
                return None;
            }
            Some(trim_ows(&rest[1..]))
        })
}

/// Strip optional whitespace (SP / HTAB) at both ends.
fn trim_ows(mut value: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = value {
        value = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = value {
        value = rest;
    }
    value
}

/// What the framing headers of a response say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FramingHeaders {
    /// `Content-Length`, `None` when absent OR overridden by chunked.
    pub content_length: Option<usize>,
    /// The final transfer coding is `chunked`.
    pub chunked: bool,
}

/// `Content-Length` and `Transfer-Encoding` of a header block.  Chunked wins
/// over Content-Length (RFC 9112 §6.3 rule 3); `Err(())` = malformed: a
/// Content-Length that is not a number or does not fit, or two that differ
/// (§6.3 rule 5).  Only a FINAL `chunked` coding frames the body as chunked
/// (`gzip, chunked` is chunked).
///
/// Review A9-1 (2026-11-26): a Transfer-Encoding whose final coding is NOT
/// `chunked` (`gzip`, `chunked, gzip`, an empty value) is now malformed.
/// It used to fall back to Content-Length framing, but RFC 9112 §6.3 makes
/// such a response close-delimited at best and a request-smuggling shape
/// when a Content-Length rides along; this client never asks for a coding,
/// so refusing is the safe reading.  Several Transfer-Encoding lines form
/// one list (RFC 9110 §5.3): the final coding is the last line's last one.
///
/// efs2-followup-review F-9 (2026-11-26): the A9-1 rule refused legitimate
/// responses for every outbound caller (`llm_remote`, weather, webhooks
/// ...).  Empty list elements are ignored (RFC 9110 §5.6.1: `chunked,` is
/// `chunked`), and `identity` — the no-op coding older servers still send —
/// is dropped, so `Transfer-Encoding: identity` frames like no header.  A
/// header with no element at all stays malformed.  Body-less responses
/// (204 / 304 / HEAD) do not consult this; see `framing_headers_for`.
pub fn framing_headers(block: &[u8]) -> Result<FramingHeaders, ()> {
    let mut any_te = false;
    let mut any_element = false;
    let mut last: Option<&[u8]> = None;
    for value in header_values(block, b"Transfer-Encoding") {
        any_te = true;
        for element in value.split(|&b| b == b',').map(trim_ows) {
            if element.is_empty() {
                continue;
            }
            any_element = true;
            if element.eq_ignore_ascii_case(b"identity") {
                continue;
            }
            last = Some(element);
        }
    }
    if any_te && !any_element {
        return Err(());
    }
    let chunked = match last {
        None => false,
        Some(coding) if coding.eq_ignore_ascii_case(b"chunked") => true,
        Some(_) => return Err(()),
    };
    let mut length: Option<usize> = None;
    for value in header_values(block, b"Content-Length") {
        let n = match parse_content_length(value) {
            ContentLength::Value(n) if value.iter().all(u8::is_ascii_digit) => n,
            _ => return Err(()),
        };
        if length.is_some_and(|seen| seen != n) {
            return Err(());
        }
        length = Some(n);
    }
    Ok(FramingHeaders {
        content_length: if chunked { None } else { length },
        chunked,
    })
}

/// `framing_headers` for a response with `status` to a request with
/// `method` (F-9, 2026-11-26): a response that carries no body by status or
/// method is never refused over its framing headers — there is nothing to
/// frame, and a 204/304 with an odd Transfer-Encoding used to fail the call.
pub fn framing_headers_for(method: &[u8], status: u16, block: &[u8]) -> Result<FramingHeaders, ()> {
    if body_framing(method, status, None, false, false) == BodyFraming::None {
        return Ok(FramingHeaders {
            content_length: None,
            chunked: false,
        });
    }
    framing_headers(block)
}

/// Length of a complete INTERIM (1xx other than 101) response at the start
/// of `raw`, which the client must skip: the final response follows it
/// (RFC 9110 §15.2).  A 103 Early Hints used to end the receive loop at its
/// own header block.  `None` = `raw` does not start with one (yet).
pub fn interim_response_len(raw: &[u8]) -> Option<usize> {
    let status = parse_status(raw)?;
    if !(100..200).contains(&status) || status == 101 {
        return None;
    }
    raw.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

/// Total length of the complete interim responses at the start of `raw`
/// (zero or more, back to back) — what the client drains before the final
/// response.
pub fn interim_prefix_len(raw: &[u8]) -> usize {
    let mut total = 0usize;
    while let Some(n) = raw.get(total..).and_then(interim_response_len) {
        total += n;
    }
    total
}

/// Review A9-2 (2026-11-26): would appending `incoming` bytes exceed the
/// response cap?  Bytes of interim responses already drained (`skipped`)
/// count too — draining them used to shrink the buffer, so an endless 1xx
/// stream was bounded only by the response deadline, never by the cap.
pub fn over_response_cap(kept: usize, skipped: usize, incoming: usize, cap: usize) -> bool {
    kept.saturating_add(skipped).saturating_add(incoming) > cap
}
