//! Pure-Rust codecs and parsers used by the remote LLM stack.
//!
//! Kept as a **leaf module** (no kernel imports, no driver imports) so
//! host tests can `#[path]`-mount it and exercise the algorithms on
//! synthetic byte streams.  Mirrors the design of
//! `kernel::agent_tag_scanner` (mounted at `tests/kernel_unit_tests.rs`).
//!
//! Contents:
//!
//! * [`find_bytes`] — needle-in-haystack scan; used by every other
//!   parser here for substring lookup.
//! * [`hex_nibble`] — single hex digit decoder.
//! * [`json_unescape`] — minimal JSON string escape decoder (\n, \r,
//!   \t, \", \\, \uXXXX with UTF-8 encoding incl. surrogate-pair
//!   combining; lone surrogates decode to U+FFFD).
//! * [`base64_encode_std`] — RFC 4648 §4 standard base64 with `=`
//!   padding.  Used to embed image bytes into `data:image/...;base64,`
//!   URLs for vision chat-completion requests.
//! * [`extract_delta_content`] — pulls `delta.content` from an SSE
//!   chat-completion chunk's JSON payload.
//! * [`process_sse_event`] — drives one complete SSE event (split on
//!   `\n\n` by the caller) through delta extraction, JSON unescaping,
//!   and per-token callback.
//! * [`sniff_image_mime`] — magic-byte sniff for JPEG / PNG / GIF /
//!   WebP, matching the four formats `OpenAI` Vision accepts.
//!
//! The kernel's `llm_remote` and `cli` modules import these directly;
//! tests mount this file to verify the algorithms against fixtures.

#![allow(dead_code)]

use alloc::vec::Vec;

/// Find `needle` in `haystack`; returns byte offset of the first match.
/// O(n*m) — fine for chat-completion JSON (n ~ 4 KB, m ~ 16 bytes).
pub fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Decode a single ASCII hex digit (`0-9`, `a-f`, `A-F`) into its 4-bit value.
pub fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Minimal JSON string-escape decoder.  Handles the standard escapes
/// `\n \r \t \" \\` plus `\uXXXX`.  BMP code points are UTF-8 encoded
/// in 1–3 bytes; a surrogate pair (`\uD800`–`\uDBFF` immediately
/// followed by `\uDC00`–`\uDFFF`) is combined into the astral code
/// point and emitted as its 4-byte UTF-8 encoding.  Lone surrogates —
/// a high surrogate not followed by a valid low, or a bare low — emit
/// U+FFFD (2026-10-27: streamed chat deltas carrying emoji or CJK
/// ext-B previously decoded as two invalid 3-byte sequences; the
/// decoder now never emits invalid UTF-8).  Writes into `out` up to
/// its capacity; returns bytes written.
pub fn json_unescape(s: &[u8], out: &mut [u8]) -> usize {
    // Four-hex-digit `\uXXXX` payload starting at `s[at]`; mirrors the
    // strict `at + 3 < s.len()` bound the main loop has always used.
    let parse_hex4 = |s: &[u8], at: usize| -> Option<u16> {
        if at + 3 >= s.len() {
            return None;
        }
        let h1 = u16::from(hex_nibble(s[at])?);
        let h2 = u16::from(hex_nibble(s[at + 1])?);
        let h3 = u16::from(hex_nibble(s[at + 2])?);
        let h4 = u16::from(hex_nibble(s[at + 3])?);
        Some((h1 << 12) | (h2 << 8) | (h3 << 4) | h4)
    };
    let mut wi = 0;
    let mut ri = 0;
    while ri < s.len() && wi < out.len() {
        if s[ri] == b'\\' && ri + 1 < s.len() {
            ri += 1;
            if s[ri] == b'u' && ri + 4 < s.len() {
                let parsed = parse_hex4(s, ri + 1);
                if let Some(code) = parsed {
                    if (0xD800..=0xDBFF).contains(&code) {
                        // High surrogate: pair with a following
                        // `\uDC00`–`\uDFFF` escape when present.
                        let low = if ri + 6 < s.len() && s[ri + 5] == b'\\' && s[ri + 6] == b'u' {
                            parse_hex4(s, ri + 7).filter(|lo| (0xDC00..=0xDFFF).contains(lo))
                        } else {
                            None
                        };
                        if let Some(lo) = low {
                            let cp = 0x10000u32
                                + ((u32::from(code) - 0xD800) << 10)
                                + (u32::from(lo) - 0xDC00);
                            if wi + 3 < out.len() {
                                // cp ≤ 0x10FFFF, so cp >> 18 ≤ 4; the mask makes the
                                // narrowing lossless (same shape as the rows below).
                                out[wi] = 0xf0 | (((cp >> 18) & 0x3f) as u8);
                                out[wi + 1] = 0x80 | (((cp >> 12) & 0x3f) as u8);
                                out[wi + 2] = 0x80 | (((cp >> 6) & 0x3f) as u8);
                                out[wi + 3] = 0x80 | ((cp & 0x3f) as u8);
                                wi += 4;
                            }
                            ri += 11;
                        } else {
                            // Lone high surrogate → U+FFFD.
                            if wi + 2 < out.len() {
                                out[wi] = 0xef;
                                out[wi + 1] = 0xbf;
                                out[wi + 2] = 0xbd;
                                wi += 3;
                            }
                            ri += 5;
                        }
                        continue;
                    }
                    if (0xDC00..=0xDFFF).contains(&code) {
                        // Bare low surrogate → U+FFFD.
                        if wi + 2 < out.len() {
                            out[wi] = 0xef;
                            out[wi + 1] = 0xbf;
                            out[wi + 2] = 0xbd;
                            wi += 3;
                        }
                        ri += 5;
                        continue;
                    }
                    if code <= 0x7f {
                        out[wi] = code as u8;
                        wi += 1;
                    } else if code <= 0x07ff && wi + 1 < out.len() {
                        out[wi] = 0xc0 | ((code >> 6) as u8);
                        out[wi + 1] = 0x80 | ((code & 0x3f) as u8);
                        wi += 2;
                    } else if wi + 2 < out.len() {
                        out[wi] = 0xe0 | ((code >> 12) as u8);
                        out[wi + 1] = 0x80 | (((code >> 6) & 0x3f) as u8);
                        out[wi + 2] = 0x80 | ((code & 0x3f) as u8);
                        wi += 3;
                    }
                    ri += 5;
                    continue;
                }
            }
            let ch = match s[ri] {
                b'n' => b'\n',
                b'r' => b'\r',
                b't' => b'\t',
                b'"' => b'"',
                b'\\' => b'\\',
                other => other,
            };
            out[wi] = ch;
            wi += 1;
            ri += 1;
        } else {
            out[wi] = s[ri];
            wi += 1;
            ri += 1;
        }
    }
    wi
}

/// Standard base64 encoder (RFC 4648 §4) with `=` padding.  Used to
/// embed image bytes into `data:image/...;base64,<payload>` URLs for
/// multimodal chat completion requests.  The other base64 variant in
/// `smart_auth.rs` is URL-safe (`-`/`_`) — wrong alphabet for HTTP
/// data URLs, so this function ships its own table.
pub fn base64_encode_std(input: &[u8]) -> alloc::string::String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let out_len = input.len().div_ceil(3) * 4;
    let mut out = alloc::string::String::with_capacity(out_len);
    let mut i = 0;
    while i + 3 <= input.len() {
        let b0 = input[i];
        let b1 = input[i + 1];
        let b2 = input[i + 2];
        out.push(ALPHABET[((b0 >> 2) & 0x3F) as usize] as char);
        out.push(ALPHABET[(((b0 << 4) | (b1 >> 4)) & 0x3F) as usize] as char);
        out.push(ALPHABET[(((b1 << 2) | (b2 >> 6)) & 0x3F) as usize] as char);
        out.push(ALPHABET[(b2 & 0x3F) as usize] as char);
        i += 3;
    }
    let remaining = input.len() - i;
    if remaining == 1 {
        let b0 = input[i];
        out.push(ALPHABET[((b0 >> 2) & 0x3F) as usize] as char);
        out.push(ALPHABET[((b0 << 4) & 0x3F) as usize] as char);
        out.push('=');
        out.push('=');
    } else if remaining == 2 {
        let b0 = input[i];
        let b1 = input[i + 1];
        out.push(ALPHABET[((b0 >> 2) & 0x3F) as usize] as char);
        out.push(ALPHABET[(((b0 << 4) | (b1 >> 4)) & 0x3F) as usize] as char);
        out.push(ALPHABET[((b1 << 2) & 0x3F) as usize] as char);
        out.push('=');
    }
    out
}

/// Find the `"content":"..."` value inside the `"delta":` object of an
/// SSE chat-completion event.  Returns the raw bytes between the
/// quotes (still JSON-escaped — caller must unescape).  None on shape
/// mismatch (e.g. `delta.content` is null for role-only / finish-only
/// deltas).
pub fn extract_delta_content(json: &[u8]) -> Option<&[u8]> {
    let delta_pos = find_bytes(json, b"\"delta\"")?;
    let after_delta = &json[delta_pos..];
    let content_rel = find_bytes(after_delta, b"\"content\":")?;
    let mut abs = content_rel + b"\"content\":".len();
    while abs < after_delta.len()
        && (after_delta[abs] == b' '
            || after_delta[abs] == b'\t'
            || after_delta[abs] == b'\r'
            || after_delta[abs] == b'\n')
    {
        abs += 1;
    }
    if abs + 4 <= after_delta.len() && &after_delta[abs..abs + 4] == b"null" {
        return None;
    }
    if abs >= after_delta.len() || after_delta[abs] != b'"' {
        return None;
    }
    let start = abs + 1;
    let mut i = start;
    while i < after_delta.len() {
        if after_delta[i] == b'"' {
            let mut bs = 0usize;
            let mut scan = i;
            while scan > start && after_delta[scan - 1] == b'\\' {
                bs += 1;
                scan -= 1;
            }
            if bs.is_multiple_of(2) {
                return Some(&after_delta[start..i]);
            }
        }
        i += 1;
    }
    None
}

/// Find the next SSE event terminator in an accumulator buffer.
/// Returns `(end_pos, sep_len)` where `end_pos` is the offset of the
/// terminator's start (i.e. the event payload is `buf[..end_pos]`)
/// and `sep_len` is the terminator length (4 for `\r\n\r\n`, 2 for
/// bare `\n\n`).  Callers drain `end_pos + sep_len` bytes.
///
/// Per RFC 8895 §9 the canonical terminator is `\r\n\r\n`, which is
/// what Azure / `OpenAI` emit on chat-completion streams.  Some
/// LF-normalising proxies forward `\n\n` instead — both shapes are
/// accepted.  CRLF wins on a tie because every CRLF response
/// contains an LF-LF substring at the embedded `\n\r\n` positions
/// that we DO want to ignore.
pub fn find_sse_event_boundary(buf: &[u8]) -> Option<(usize, usize)> {
    if let Some(p) = find_bytes(buf, b"\r\n\r\n") {
        // CRLF terminator: also check if a bare `\n\n` appeared
        // EARLIER (LF-normalised event preceding a CRLF event in a
        // mixed-encoding stream).  Use the earlier match.
        if let Some(lf) = find_bytes(buf, b"\n\n") {
            if lf < p {
                return Some((lf, 2));
            }
        }
        return Some((p, 4));
    }
    find_bytes(buf, b"\n\n").map(|p| (p, 2))
}

/// Process one SSE event.  An event is a sequence of lines; the only
/// line type we care about is `data: <payload>`.  Multiple `data:`
/// lines per event get concatenated with `\n` per SSE spec.  `data:
/// [DONE]` sets `hit_done` so the caller can stop reading.
///
/// Extracted `content` deltas are JSON-unescaped, appended to `out`
/// (up to capacity), announced via `on_token` per delta.
pub fn process_sse_event<G: FnMut(&[u8])>(
    event: &[u8],
    out: &mut [u8],
    bytes_written: &mut usize,
    hit_done: &mut bool,
    on_token: &mut G,
) {
    let mut data_payload: Vec<u8> = Vec::new();
    let mut start = 0usize;
    while start < event.len() {
        let line_end = event[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(event.len(), |p| start + p);
        let mut line = &event[start..line_end];
        if !line.is_empty() && *line.last().unwrap() == b'\r' {
            line = &line[..line.len() - 1];
        }
        if !line.is_empty() && line[0] != b':' {
            if let Some(rest) = line.strip_prefix(b"data:") {
                let payload = rest.strip_prefix(b" ").unwrap_or(rest);
                if payload == b"[DONE]" {
                    *hit_done = true;
                    return;
                }
                if !data_payload.is_empty() {
                    data_payload.push(b'\n');
                }
                data_payload.extend_from_slice(payload);
            }
        }
        start = line_end + 1;
    }
    if data_payload.is_empty() {
        return;
    }
    let Some(content_raw) = extract_delta_content(&data_payload) else {
        return;
    };
    let mut decoded = [0u8; 1024];
    let dec_len = json_unescape(content_raw, &mut decoded);
    if dec_len == 0 {
        return;
    }
    let delta = &decoded[..dec_len];
    on_token(delta);
    let remaining = out.len().saturating_sub(*bytes_written);
    let copy = delta.len().min(remaining);
    if copy > 0 {
        out[*bytes_written..*bytes_written + copy].copy_from_slice(&delta[..copy]);
        *bytes_written += copy;
    }
}

/// Extract the text delta from an Anthropic SSE `content_block_delta` event.
/// Shape: `{"type":"content_block_delta","delta":{"type":"text_delta","text":"<text>"}}`
pub fn extract_anthropic_delta(json: &[u8]) -> Option<&[u8]> {
    find_bytes(json, b"\"text_delta\"")?;
    let td_pos = find_bytes(json, b"\"text_delta\"")?;
    let after = &json[td_pos..];
    let text_rel = find_bytes(after, b"\"text\":")?;
    let mut abs = text_rel + b"\"text\":".len();
    while abs < after.len() && (after[abs] == b' ' || after[abs] == b'\t') {
        abs += 1;
    }
    if abs >= after.len() || after[abs] != b'"' {
        return None;
    }
    let start = abs + 1;
    let mut end = start;
    while end < after.len() {
        if after[end] == b'"' {
            let mut bs = 0usize;
            let mut scan = end;
            while scan > start && after[scan - 1] == b'\\' {
                bs += 1;
                scan -= 1;
            }
            if bs.is_multiple_of(2) {
                return Some(&after[start..end]);
            }
        }
        end += 1;
    }
    None
}

/// Extract the text from a Gemini streaming SSE chunk.
/// Shape: `{"candidates":[{"content":{"parts":[{"text":"<text>"}]}}]}`
pub fn extract_gemini_chunk_text(json: &[u8]) -> Option<&[u8]> {
    let parts_pos = find_bytes(json, b"\"parts\":")?;
    let after = &json[parts_pos..];
    let text_rel = find_bytes(after, b"\"text\":")?;
    let mut abs = text_rel + b"\"text\":".len();
    while abs < after.len() && (after[abs] == b' ' || after[abs] == b'\t') {
        abs += 1;
    }
    if abs >= after.len() || after[abs] != b'"' {
        return None;
    }
    let start = abs + 1;
    let mut end = start;
    while end < after.len() {
        if after[end] == b'"' {
            let mut bs = 0usize;
            let mut scan = end;
            while scan > start && after[scan - 1] == b'\\' {
                bs += 1;
                scan -= 1;
            }
            if bs.is_multiple_of(2) {
                return Some(&after[start..end]);
            }
        }
        end += 1;
    }
    None
}

/// Process one Anthropic SSE event (`content_block_delta` → text, `message_stop` → done).
pub fn process_anthropic_sse_event<G: FnMut(&[u8])>(
    event: &[u8],
    out: &mut [u8],
    bytes_written: &mut usize,
    hit_done: &mut bool,
    on_token: &mut G,
) {
    let mut data_payload: Vec<u8> = Vec::new();
    let mut start = 0usize;
    while start < event.len() {
        let line_end = event[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(event.len(), |p| start + p);
        let mut line = &event[start..line_end];
        if !line.is_empty() && *line.last().unwrap() == b'\r' {
            line = &line[..line.len() - 1];
        }
        if !line.is_empty() && line[0] != b':' {
            if let Some(rest) = line.strip_prefix(b"data:") {
                let payload = rest.strip_prefix(b" ").unwrap_or(rest);
                if !data_payload.is_empty() {
                    data_payload.push(b'\n');
                }
                data_payload.extend_from_slice(payload);
            }
        }
        start = line_end + 1;
    }
    if data_payload.is_empty() {
        return;
    }
    if find_bytes(&data_payload, b"\"message_stop\"").is_some() {
        *hit_done = true;
        return;
    }
    let Some(content_raw) = extract_anthropic_delta(&data_payload) else {
        return;
    };
    let mut decoded = [0u8; 1024];
    let dec_len = json_unescape(content_raw, &mut decoded);
    if dec_len == 0 {
        return;
    }
    let delta = &decoded[..dec_len];
    on_token(delta);
    let remaining = out.len().saturating_sub(*bytes_written);
    let copy = delta.len().min(remaining);
    if copy > 0 {
        out[*bytes_written..*bytes_written + copy].copy_from_slice(&delta[..copy]);
        *bytes_written += copy;
    }
}

/// Process one Gemini streaming SSE event.  Each event is a full incremental JSON chunk.
/// `"STOP"` in the payload signals end of stream.
pub fn process_gemini_sse_event<G: FnMut(&[u8])>(
    event: &[u8],
    out: &mut [u8],
    bytes_written: &mut usize,
    hit_done: &mut bool,
    on_token: &mut G,
) {
    let mut data_payload: Vec<u8> = Vec::new();
    let mut start = 0usize;
    while start < event.len() {
        let line_end = event[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(event.len(), |p| start + p);
        let mut line = &event[start..line_end];
        if !line.is_empty() && *line.last().unwrap() == b'\r' {
            line = &line[..line.len() - 1];
        }
        if !line.is_empty() && line[0] != b':' {
            if let Some(rest) = line.strip_prefix(b"data:") {
                let payload = rest.strip_prefix(b" ").unwrap_or(rest);
                if !data_payload.is_empty() {
                    data_payload.push(b'\n');
                }
                data_payload.extend_from_slice(payload);
            }
        }
        start = line_end + 1;
    }
    if data_payload.is_empty() {
        return;
    }
    if find_bytes(&data_payload, b"\"STOP\"").is_some() {
        *hit_done = true;
    }
    let Some(content_raw) = extract_gemini_chunk_text(&data_payload) else {
        return;
    };
    let mut decoded = [0u8; 1024];
    let dec_len = json_unescape(content_raw, &mut decoded);
    if dec_len == 0 {
        return;
    }
    let delta = &decoded[..dec_len];
    on_token(delta);
    let remaining = out.len().saturating_sub(*bytes_written);
    let copy = delta.len().min(remaining);
    if copy > 0 {
        out[*bytes_written..*bytes_written + copy].copy_from_slice(&delta[..copy]);
        *bytes_written += copy;
    }
}

/// Extract a tool call from the model's output.  Assumes the model
/// emits JSON of the form `{"name":"<tool>","arguments":{"key":"val"...}}`,
/// possibly wrapped in `<tool_call>...</tool_call>` or `<|python_tag|>`.
/// Scans for the `"name"` field and (optionally) the first
/// string-valued entry inside the `"arguments"`/`"parameters"` object.
/// No real JSON parser — the kernel has no serde and the shape is
/// extremely regular for the tool-call subset accepted.
///
/// Returns `(name_slice, optional_first_string_arg_slice)`.
pub fn extract_tool_call(output: &[u8]) -> Option<(&[u8], Option<&[u8]>)> {
    let name = scan_string_field(output, b"\"name\"")?;
    let args_pos = match (
        find_subsequence(output, b"\"arguments\""),
        find_subsequence(output, b"\"parameters\""),
    ) {
        (Some(a), Some(p)) => Some(a.min(p)),
        (Some(a), None) => Some(a),
        (None, Some(p)) => Some(p),
        (None, None) => None,
    };
    let first_arg = args_pos.and_then(|pos| {
        let tail = &output[pos..];
        let colon = tail.iter().position(|&b| b == b':')?;
        let after = &tail[colon + 1..];
        let brace = after.iter().position(|&b| b == b'{')?;
        let inside = &after[brace + 1..];
        let inner_colon = inside.iter().position(|&b| b == b':')?;
        let after_inner_colon = &inside[inner_colon + 1..];
        let q1 = after_inner_colon.iter().position(|&b| b == b'"')?;
        let value_start = q1 + 1;
        let rest = &after_inner_colon[value_start..];
        let q2 = rest.iter().position(|&b| b == b'"')?;
        Some(&rest[..q2])
    });
    Some((name, first_arg))
}

/// Scan `haystack` for `key` followed by `:` and a quoted string.
/// Returns the slice between the matching quotes (no escape handling
/// — fine for tool names which are ASCII identifiers).
pub fn scan_string_field<'a>(haystack: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let pos = find_subsequence(haystack, key)?;
    let after_key = &haystack[pos + key.len()..];
    let colon = after_key.iter().position(|&b| b == b':')?;
    let after_colon = &after_key[colon + 1..];
    let q1 = after_colon.iter().position(|&b| b == b'"')?;
    let value_start = q1 + 1;
    let rest = &after_colon[value_start..];
    let q2 = rest.iter().position(|&b| b == b'"')?;
    Some(&rest[..q2])
}

/// Linear search for `needle` inside `haystack` — empty needle and
/// over-long needle both return None (stricter than `find_bytes`).
/// Kept distinct so historical call-site semantics aren't perturbed.
pub fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Common validation for tool names extracted from model output.
/// Used by the chat dispatcher and the multi-turn `ReAct` loop's
/// pre-iteration check.
pub fn tool_name_valid(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// MIME-sniff an image buffer.  Returns one of the four OpenAI-Vision
/// MIME types (`image/jpeg`, `image/png`, `image/gif`, `image/webp`)
/// or None when the magic bytes don't match a known container.
pub fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some("image/jpeg");
    }
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        return Some("image/png");
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}
