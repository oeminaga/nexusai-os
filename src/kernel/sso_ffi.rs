//! C ABI for the `MicroPython` `_sso` native (2026-12-29), used by
//! `micropython_port/sso.py`: one request of an app to its sign-in server.
//! The rules are those of `pdf.fetch` (`pdf_fetch::exchange`).  The answer
//! holds tokens: no byte of it or of the request is logged, and the C side
//! drops it (overwritten) as soon as it is copied.

use alloc::string::String;

use crate::kernel::pdf_fetch::{exchange, Ask};
use crate::kernel::pdf_ffi::{bytes, with_tick, Fail};

const MAX_ANSWER: usize = 64 * 1024;

/// GET `url`, or with a form body POST it.  Returns the HTTP status; the
/// answer is then with `nexusai_pdf_data`.
///
/// # Safety
/// `url` and `form` valid for their lengths and unchanged during the call.
#[no_mangle]
pub unsafe extern "C" fn nexusai_sso_ask(
    url: *const u8,
    url_len: usize,
    form: *const u8,
    form_len: usize,
    stack_used: usize,
) -> i32 {
    use crate::kernel::sandbox::{check_or_audit, Capability};
    // SAFETY: forwarded caller contract.
    let (url, form) = unsafe { (bytes(url, url_len), bytes(form, form_len)) };
    let url = core::str::from_utf8(url).unwrap_or("");
    with_tick(stack_used, |tick, last| {
        if !check_or_audit(Capability::NetworkOut, "ffi_sso_ask") {
            let why = "this script has no right to use the network";
            return Err(Fail::Net(String::from(why)));
        }
        // A form can carry what an app was just told about a patient.
        if crate::kernel::llm_engine::records_held() {
            let why = "not while patient records are held";
            return Err(Fail::Net(String::from(why)));
        }
        let ask = Ask {
            method: if form.is_empty() { b"GET" } else { b"POST" },
            headers: &[
                ("Accept", "application/json"),
                ("Content-Type", "application/x-www-form-urlencoded"),
            ][..if form.is_empty() { 1 } else { 2 }],
            body: form,
            max: MAX_ANSWER,
            any_status: true,
        };
        let answer = exchange(url, false, &ask, tick).map_err(Fail::Net)?;
        last.data = answer.body;
        Ok(i32::from(answer.status))
    })
}
