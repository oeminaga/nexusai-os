//! Minimal HTTP/1.1 stub of the OpenBao API for the AppRole, renewal, 403
//! re-login and verify-only tests (production gate "OpenBao hardening").
//! Plain std threads and sockets, so it serves the async client and the
//! blocking bundle signer alike.  One request per connection
//! (`Connection: close`); every request is recorded for the assertions.
//! Included by `src/openbao_auth.rs` (unit tests) and `tests/hardened.rs`.
#![allow(dead_code)]

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
};

#[derive(Debug, Clone)]
pub struct StubRequest {
    pub method: String,
    /// Path after `/v1/`, without a query.
    pub path: String,
    /// The `X-Vault-Token` header, when sent.
    pub token: Option<String>,
    pub body: String,
}

pub struct Stub {
    pub address: SocketAddr,
    requests: Arc<Mutex<Vec<StubRequest>>>,
}

impl Stub {
    /// Serves until the process exits.  `handler` answers (status, JSON body).
    pub fn start<F>(mut handler: F) -> Self
    where
        F: FnMut(&StubRequest) -> (u16, String) + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
        let address = listener.local_addr().expect("stub address");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let Some(request) = read_request(&mut stream) else {
                    continue;
                };
                let (status, body) = handler(&request);
                recorded.lock().unwrap().push(request);
                let response = format!(
                    "HTTP/1.1 {status} Stub\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self { address, requests }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.address)
    }

    pub fn requests(&self) -> Vec<StubRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn count(&self, path: &str) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.path == path)
            .count()
    }
}

fn read_request(stream: &mut TcpStream) -> Option<StubRequest> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 4096];
    let (header_end, content_length) = loop {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..position]).to_string();
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            break (position + 4, length);
        }
        if bytes.len() > 1024 * 1024 {
            return None;
        }
    };
    while bytes.len() < header_end + content_length {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    let headers = String::from_utf8_lossy(&bytes[..header_end]).to_string();
    let mut lines = headers.lines();
    let mut start = lines.next()?.split_whitespace();
    let method = start.next()?.to_owned();
    let target = start.next()?;
    let path = target
        .split('?')
        .next()?
        .trim_start_matches("/v1/")
        .to_owned();
    let token = lines.find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("x-vault-token")
            .then(|| value.trim().to_owned())
    });
    let body = String::from_utf8_lossy(&bytes[header_end..]).to_string();
    Some(StubRequest {
        method,
        path,
        token,
        body,
    })
}
