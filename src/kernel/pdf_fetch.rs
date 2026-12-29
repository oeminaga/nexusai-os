//! A PDF, HTML, Word or `PowerPoint` file from an `https://` address (2026-12-28): glue between
//! `pdf_url.rs` and the HTTPS client, for the `pdf` and `doc` console verbs and Python.
//!
//! The rules for outbound traffic stay (UCF NET-001): the server must be
//! trusted (`server-pin`), and its name on the allow-list.  An address in a line
//! a person typed is allowed while the device works on that line, also for the
//! agent and for a script the line started; else they reach only what is on the
//! list.  A name that leads to a
//! private address is refused, unless the address itself was typed.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use spin::Mutex;

use crate::kernel::https_client::{
    self as https, CloudClientError, CloudRequest, CloudResponse, ConnectOptions,
};
use crate::kernel::net_policy::{Error, NET_POLICY};
use crate::kernel::pdf_cli::Family;
use crate::kernel::pdf_url::{addresses, ipv4, names, parse};
use crate::kernel::{dns, net};

/// What the HTTPS client takes for one answer, less its head.
const MAX_BODY: usize = 16 * 1024 * 1024;
/// The client's own clocks (10 s and 30 s) end these waits before the counts.
const POLLS: usize = 60_000_000;

/// The addresses of the line a person typed, while the device works on it
/// (2026-12-29); nothing else of the line, and overwritten at its end.  An
/// address in it may be opened by whatever that line started: a step of a plan,
/// the agent, a script it wrote.  The whole address, not its server: a page
/// could tell the agent to send data to another address of the same server.
static TYPED: Mutex<Option<String>> = Mutex::new(None);

/// Ends with the line.
pub struct TypedLine(());

impl TypedLine {
    /// `None` inside another typed line, which stays the one that counts.
    #[must_use]
    pub fn begin(line: &[u8]) -> Option<Self> {
        let mut typed = TYPED.lock();
        if typed.is_some() {
            return None;
        }
        let line = core::str::from_utf8(line).unwrap_or("");
        // Room for all of it at once: growing would leave copies behind.
        let mut kept = String::with_capacity(line.len() + 1);
        for a in addresses(line) {
            kept.push_str(a);
            kept.push('\n');
        }
        *typed = Some(kept);
        Some(Self(()))
    }
}

impl Drop for TypedLine {
    fn drop(&mut self) {
        if let Some(kept) = TYPED.lock().take() {
            wipe(kept.into_bytes());
        }
    }
}

/// Overwrite, then free.
pub fn wipe(mut b: Vec<u8>) {
    b.fill(0);
    // The compiler must not drop the stores as dead.
    core::hint::black_box(&b);
}

fn typed(url: &str) -> bool {
    TYPED.lock().as_deref().is_some_and(|line| names(line, url))
}

/// Is this a PDF file?  Readers accept some bytes before the mark; a web page
/// has none.
pub fn is_pdf(data: &[u8]) -> bool {
    data[..data.len().min(1024)]
        .windows(5)
        .any(|w| w == b"%PDF-")
}

/// Allow-list entries for one download.
struct Pass {
    host: Option<String>,
    cidr: Option<String>,
}

impl Pass {
    fn new(host: &str) -> Result<Self, Error> {
        let mut pass = Self {
            host: None,
            cidr: None,
        };
        if !NET_POLICY.is_allowed(host) {
            NET_POLICY.add_allow_host(host)?;
            pass.host = Some(String::from(host));
        }
        if let Some(ip) = ipv4(host).filter(|ip| !NET_POLICY.is_ip_allowed(*ip)) {
            let [a, b, c, d] = ip;
            let cidr = format!("{a}.{b}.{c}.{d}/32");
            NET_POLICY.add_allow_cidr(&cidr)?;
            pass.cidr = Some(cidr);
        }
        Ok(pass)
    }
}

impl Drop for Pass {
    fn drop(&mut self) {
        if let Some(h) = &self.host {
            NET_POLICY.remove_allow_host(h);
        }
        if let Some(c) = &self.cidr {
            NET_POLICY.remove_allow_cidr(c);
        }
    }
}

/// What [`exchange`] sends besides the address.
pub struct Ask<'a> {
    pub method: &'a [u8],
    pub headers: &'a [(&'a str, &'a str)],
    pub body: &'a [u8],
    pub max: usize,
    /// See `ConnectOptions::any_status`.
    pub any_status: bool,
}

/// One request to an `https://` address, under the rules at the top of this
/// file.  `person`: the address is in a line somebody typed.  `tick` = true
/// stops.  The error text names no part of the address.
pub fn exchange(
    url: &str,
    person: bool,
    ask: &Ask<'_>,
    tick: &mut dyn FnMut() -> bool,
) -> Result<CloudResponse, String> {
    let to = parse(url)?;
    if !net::is_up() {
        return Err("the network is down (net status)".into());
    }
    let _pass = if person || typed(url) {
        let full = |_| "the outbound allow-list is full";
        Some(Pass::new(to.host).map_err(full)?)
    } else {
        None
    };
    if !NET_POLICY.is_allowed(to.host) {
        crate::kernel::net_policy::audit_net_deny_host(to.host);
        return Err("this server is not on the outbound allow-list".into());
    }
    // Behind a proxy the names are the proxy's work.
    let ip = if https::proxy_status().is_some() {
        [0; 4]
    } else if let Some(ip) = ipv4(to.host) {
        ip
    } else {
        dns::resolve(to.host).ok_or("the server name was not found (DNS)")?
    };
    if https::proxy_status().is_none() && !NET_POLICY.is_ip_allowed(ip) {
        crate::kernel::net_policy::audit_net_deny_ip(ip);
        return Err("this name leads to a private address, which is not allowed".into());
    }
    let request = CloudRequest {
        method: ask.method,
        host: to.host,
        path: to.path,
        headers: ask.headers,
        body: ask.body,
    };
    let options = ConnectOptions {
        port: to.port,
        client_auth: false,
        max_response: ask.max,
        any_status: ask.any_status,
    };
    let mut stopped = false;
    let answer =
        https::https_request_with_options_and_progress(ip, &request, options, POLLS, POLLS, || {
            stopped = stopped || tick();
            if stopped {
                https::request_abort();
            }
        });
    https::clear_abort_request();
    if stopped {
        return Err("stopped".into());
    }
    answer.map_err(why)
}

/// The file at `url`, see [`exchange`].
/// `pdf_too`: a PDF file is as good as a `Doc`.
pub fn fetch(
    url: &str,
    person: bool,
    family: Family,
    pdf_too: bool,
    tick: &mut dyn FnMut() -> bool,
) -> Result<Vec<u8>, String> {
    let accept = match family {
        Family::Pdf => "application/pdf, application/octet-stream;q=0.8",
        Family::Doc => "text/html, application/xhtml+xml, */*;q=0.8",
    };
    let ask = Ask {
        method: b"GET",
        headers: &[("Accept", accept)],
        body: &[],
        max: MAX_BODY,
        any_status: false,
    };
    let body = exchange(url, person, &ask, tick)?.body;
    if family == Family::Doc {
        if !(crate::kernel::doc_text::looks_like(&body) || pdf_too && is_pdf(&body)) {
            return Err("the server sent something else than HTML, .docx or .pptx".into());
        }
        return Ok(body);
    }
    if !is_pdf(&body) {
        return Err("the server sent something else than a PDF file".into());
    }
    Ok(body)
}

fn why(e: CloudClientError) -> String {
    match e {
        CloudClientError::NoNetwork => "the network is down (net status)",
        CloudClientError::PolicyDenied => "the outbound rules of this device refused the connection",
        CloudClientError::TcpConnect => "no connection to the server",
        CloudClientError::ProxyConnect => "the proxy made no connection",
        CloudClientError::TlsRequired | CloudClientError::EchRejected => {
            "no secure connection: the server must be trusted (server-pin add <host> <sha256>) and, \
             unless this image allows classical keys, offer post-quantum TLS 1.3"
        }
        CloudClientError::HttpError(n @ 300..=399) => {
            return format!("the server answered {n}: the file is at another address, use that one")
        }
        CloudClientError::HttpError(n) => return format!("the server answered {n}"),
        CloudClientError::BufferOverflow => "the answer is too large",
        CloudClientError::Oom => "not enough free memory",
        CloudClientError::Aborted => "stopped, or too slow",
        CloudClientError::Truncated | CloudClientError::ParseError => "the answer was cut short",
        CloudClientError::Internal => "the download failed",
    }
    .into()
}
