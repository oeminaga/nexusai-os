# `server` — Minimal HTTP/1.0 server and response parser for the sandboxed Python environment

- **Source:** `micropython_port/server.py`
- **Import:** `import server`
- **Native FFI:** none — pure Python (bridges to the kernel network stack indirectly via `socket.py` loopback)
- **Category:** Networking

## Overview

A CPython `http.server`-compatible shim providing `HTTPServer`, `BaseHTTPRequestHandler`,
`SimpleHTTPRequestHandler`, and a client-side `HTTPResponse` plus a `parse_response`
convenience parser. It is built entirely on the NexusAI OS `socket.py` loopback, so it
works without real network hardware. Only HTTP/1.0 semantics are implemented
(`http_version = 'HTTP/1.0'`, one request per connection, `Connection: close` behavior
implied); `handle_one_request` processes a single request line and a flat, lowercase
header dict (no `email.message` objects, no chunked transfer). Logging methods
(`log_request`/`log_error`/`log_message`) are silent no-ops, as is conventional on
bare metal. There are no feature gates or capability checks in this module; the only
prerequisite is a working `socket` module.

## Constants and module variables

None. (The status-code table `_STATUS` and `SimpleHTTPRequestHandler._body` are
private; `server_version`, `http_version`, and `default_request_version` are class
attributes of `BaseHTTPRequestHandler`, documented under that class.)

## Functions

### `parse_response(raw)`

- **Signature:** `parse_response(raw)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `raw` | `bytes` or `bytearray` | — | Raw HTTP response bytes (status line + headers + body) |

- **Returns:** `HTTPResponse` — status code parsed from the status line, reason phrase, lowercased header dict, and everything after the header/body separator as the body.
- **Errors:** Returns an `HTTPResponse(0, '', {}, body)`-style sentinel (status `0`, empty reason) when the header block is empty; if the status line has fewer than 2 space-separated parts, the code becomes `0` and the reason `''`. No exceptions are raised for malformed input.
- **Note:** Accepts `\r\n\r\n` or `\n\n` as the header/body separator; a missing separator yields an empty body and treats the whole input as the header block.

## Classes

### `HTTPServer(server_address, RequestHandlerClass)`

Minimal synchronous HTTP server backed by `socket.py` loopback. Binds and listens in
the constructor; subclasses and context-manager friendly.

- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `server_address` | tuple `(host, port)` | — | Address to bind the listening socket to |
  | `RequestHandlerClass` | class (callable) | — | Request-handler class; instantiated per accepted connection as `RequestHandlerClass(conn, addr, self)` |

- **Instance attributes:** `server_address` (the bound address), `RequestHandlerClass` (the handler class).

#### `server_bind()`

- **Signature:** `server_bind()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** none
- **Note:** No-op — the socket is already bound in `__init__`. Present for CPython `http.server` API compatibility.

#### `server_activate()`

- **Signature:** `server_activate()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** none
- **Note:** No-op — the socket is already listening in `__init__`. Present for CPython API compatibility.

#### `handle_request()`

- **Signature:** `handle_request()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** Exceptions from the handler propagate after the connection is closed (the `finally` in this method closes `conn` regardless).
- **Note:** Accepts exactly one connection, runs the handler class against it, then closes the connection.

#### `serve_forever(poll_interval=0.5)`

- **Signature:** `serve_forever(poll_interval=0.5)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `poll_interval` | float | `0.5` | Accepted for CPython compatibility; **ignored** — this implementation is blocking `accept()`-driven, not poll-based |

- **Returns:** `None` (loops until `shutdown()` is called)
- **Errors:** A handler exception propagates out of the loop (it is not caught per-request).
- **Note:** `poll_interval` is not used; the loop calls `handle_request()` directly.

#### `shutdown()`

- **Signature:** `shutdown()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** none
- **Note:** Sets an internal flag so `serve_forever` exits after the current `handle_request` returns. Because `handle_request` blocks in `accept()`, shutdown only takes effect after the next accepted connection finishes.

#### `server_close()`

- **Signature:** `server_close()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** none
- **Note:** Closes the listening socket.

#### `__enter__()` / `__exit__(*args)`

- **Signature:** `__enter__()` / `__exit__(*args)`
- **Parameters:** `__exit__` accepts and ignores any exception info.
- **Returns:** `__enter__` returns `self`; `__exit__` returns `None`.
- **Errors:** none
- **Note:** Context-manager protocol; `__exit__` calls `server_close()`.

#### `__repr__()`

- **Signature:** `__repr__()`
- **Parameters:** none
- **Returns:** `str` — `'<HTTPServer host:port>'`.
- **Errors:** none

### `BaseHTTPRequestHandler(conn, client_address, server)`

Base request handler; subclass it and define `do_GET` / `do_POST` / `do_*` methods.
The constructor runs the full lifecycle synchronously: `setup()` → `handle()` →
`finish()`.

- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `conn` | socket | — | Accepted connection socket (supplied by `HTTPServer.handle_request`) |
  | `client_address` | tuple | — | Peer address returned by `accept()` |
  | `server` | `HTTPServer` | — | The server instance handling this request |

- **Class attributes:**

  | Name | Value | Meaning |
  |------|-------|---------|
  | `server_version` | `'NexusAI OS/0.1'` | Value sent in the `Server` response header |
  | `http_version` | `'HTTP/1.0'` | Protocol version prepended to every status line |
  | `default_request_version` | `'HTTP/0.9'` | Request version assumed when the request line has only 2 parts (no version token) |

- **Instance attributes set during handling:** `connection`, `client_address`, `server`, `rfile`/`wfile` (binary file objects from `conn.makefile`), and per-request `command`, `path`, `request_version`, and `headers` (a plain `dict` with lowercased header names, not an `email.message.Message`).

#### `setup()`

- **Signature:** `setup()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** none
- **Note:** Creates `self.rfile = connection.makefile('rb')` and `self.wfile = connection.makefile('wb')`.

#### `finish()`

- **Signature:** `finish()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** none
- **Note:** Flushes `wfile`, then closes `wfile` and `rfile`. Always runs via `finally` in `__init__`.

#### `handle()`

- **Signature:** `handle()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** none
- **Note:** Calls `handle_one_request()`. Unlike CPython's `BaseHTTPRequestHandler.handle`, this handles exactly one request per connection (no loop for persistent connections).

#### `handle_one_request()`

- **Signature:** `handle_one_request()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** Silently returns on a read failure or empty request line (exceptions from `rfile.readline()` are caught). Malformed request lines (not 2 or 3 parts) produce a `400 Bad request syntax` response via `send_error`; unimplemented methods produce a `501 Unsupported method` response.
- **Note:** Parses the request line, reads headers into the lowercased-key `self.headers` dict, then dispatches to `do_<COMMAND>` via `getattr`; missing handler methods get the 501 error. No request-body reading, `Expect: 100-continue`, or `close_connection` handling.

#### `send_response(code, message=None)`

- **Signature:** `send_response(code, message=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `code` | int | — | HTTP status code (e.g. `200`, `404`) |
  | `message` | str or `None` | `None` | Reason phrase; if `None`, looked up in the internal `_STATUS` table, falling back to `'Unknown'` |

- **Returns:** `None`
- **Errors:** none
- **Note:** Writes the status line (`HTTP/1.0 <code> <message>`) followed immediately by a `Server: <server_version>` header. Unlike CPython, no `Date` header is emitted.

#### `send_header(keyword, value)`

- **Signature:** `send_header(keyword, value)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `keyword` | str | — | Header name |
  | `value` | str | — | Header value |

- **Returns:** `None`
- **Errors:** none
- **Note:** Writes a single `keyword: value\r\n` line to `wfile`; not buffered — callers must call `end_headers()` before the body.

#### `end_headers()`

- **Signature:** `end_headers()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** none
- **Note:** Writes the blank `\r\n` line terminating the header block.

#### `send_error(code, message=None)`

- **Signature:** `send_error(code, message=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `code` | int | — | HTTP status code |
  | `message` | str or `None` | `None` | Reason phrase; if `None`, looked up in `_STATUS`, falling back to `'Error'` |

- **Returns:** `None`
- **Errors:** none
- **Note:** Sends a complete HTML error response: status line, `Content-Type: text/html`, terminated headers, then a `<h1>code message</h1>` body.

#### `send_response_only(code, message=None)`

- **Signature:** `send_response_only(code, message=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `code` | int | — | HTTP status code |
  | `message` | str or `None` | `None` | Reason phrase; if `None`, looked up in `_STATUS`, falling back to `'Unknown'` |

- **Returns:** `None`
- **Errors:** none
- **Note:** Writes only the status line — no `Server` header (contrast `send_response`). Mirrors the CPython method of the same name.

#### `log_request(code='-', size='-')`

- **Signature:** `log_request(code='-', size='-')`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `code` | str or int | `'-'` | Status code to log (ignored) |
  | `size` | str or int | `'-'` | Response size to log (ignored) |

- **Returns:** `None`
- **Errors:** none
- **Note:** **STUB** — silent no-op. Bare-metal builds have no stderr log sink; kept only for CPython API compatibility.

#### `log_error(fmt, *args)`

- **Signature:** `log_error(fmt, *args)`
- **Parameters:** `fmt` (format string) and `*args` — accepted and ignored.
- **Returns:** `None`
- **Errors:** none
- **Note:** **STUB** — silent no-op (see `log_request`).

#### `log_message(fmt, *args)`

- **Signature:** `log_message(fmt, *args)`
- **Parameters:** `fmt` (format string) and `*args` — accepted and ignored.
- **Returns:** `None`
- **Errors:** none
- **Note:** **STUB** — silent no-op (see `log_request`).

### `SimpleHTTPRequestHandler`

Subclass of `BaseHTTPRequestHandler` that serves a fixed static HTML page for any
request. Constructor is inherited unchanged from `BaseHTTPRequestHandler`
(`conn, client_address, server`); it is instantiated by `HTTPServer`, not by user
code. Unlike CPython's `SimpleHTTPRequestHandler`, it does **not** serve files from
the filesystem — the body is a single hardcoded page (`_body`, private).

#### `do_GET()`

- **Signature:** `do_GET()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** none
- **Note:** Responds `200` with `Content-Type: text/html` and the full `Content-Length`, then writes the canned HTML body.

#### `do_HEAD()`

- **Signature:** `do_HEAD()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** none
- **Note:** Same headers as `do_GET` but no body is written.

### `HTTPResponse(status, reason, headers, body)`

Minimal client-side response object for `urlopen`-style consumers.

- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `status` | int | — | HTTP status code |
  | `reason` | str | — | Reason phrase |
  | `headers` | dict | — | Header mapping; keys are looked up lowercased by `getheader` |
  | `body` | `bytes`, `bytearray`, or `str` | — | Response body; `str` is encoded `latin-1`, anything else is stored as-is |

#### `read(n=-1)`

- **Signature:** `read(n=-1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `n` | int | `-1` | `−1` returns the entire body; otherwise returns the first `n` bytes |

- **Returns:** `bytes` — the body (or its first `n` bytes). No streaming: the body is fully buffered in memory.
- **Errors:** none

#### `getheader(name, default=None)`

- **Signature:** `getheader(name, default=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `name` | str | — | Header name (matched case-insensitively by lowercasing it) |
  | `default` | any | `None` | Value returned when the header is absent |

- **Returns:** the header value, or `default` if not present.
- **Errors:** none

#### `__repr__()`

- **Signature:** `__repr__()`
- **Parameters:** none
- **Returns:** `str` — `'<HTTPResponse status reason>'`.
- **Errors:** none

## Example

Server side (device console, via the MicroPython VM):

```python
import server

class Handler(server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header('Content-Type', 'text/plain')
        self.end_headers()
        self.wfile.write(b'hello from NexusAI OS')

srv = server.HTTPServer(('127.0.0.1', 8080), Handler)
srv.serve_forever()          # blocks; srv.shutdown() from another handler ends the loop
```

Or with the static handler and a context manager:

```python
import server

with server.HTTPServer(('127.0.0.1', 8080), server.SimpleHTTPRequestHandler) as srv:
    srv.handle_request()     # serve exactly one request
```

Client-side parsing of raw response bytes:

```python
import server

resp = server.parse_response(b'HTTP/1.0 200 OK\r\nContent-Type: text/html\r\n\r\n<body>')
print(resp.status)                       # 200
print(resp.getheader('content-type'))    # text/html
print(resp.read())                       # b'<body>'
```
