# `socket` — AF_INET socket API backed by an in-process loopback registry

- **Source:** `micropython_port/socket.py`
- **Import:** `import socket`
- **Native FFI:** none — pure Python
- **Category:** Networking

## Overview

Provides a CPython-shaped `socket` API (AF_INET / SOCK_STREAM) for device-side
Python code, backed entirely by an in-process loopback registry (`_SOCKS` /
`_SERVERS`). No real network hardware or in-kernel TCP stack is used; two
sockets in the same MicroPython VM can connect, send, and receive through the
registry. The file notes that the registry can later be replaced with FFI
calls into a virtio-net / smoltcp in-kernel TCP stack when such a driver is
available. Honors bare-metal MicroPython constraints: no `@property` (all
computed state lives in instance attributes), `error` derives from `OSError`
(there is no `IOError`), and the exception chain is linear (`timeout` →
`error` → `OSError`, no diamond MRO). Behavior intentionally differs from
CPython: no real blocking (empty `recv` returns `b''` immediately with
non-blocking semantics), `setsockopt`/`shutdown` are no-ops, and all
addresses resolve to the loopback registry.

## Constants and module variables

| Name | Value / Type | Meaning |
|------|--------------|---------|
| `AF_INET` | `2` (int) | IPv4 address family |
| `AF_INET6` | `10` (int) | IPv6 address family (accepted; not functionally distinct on loopback) |
| `SOCK_STREAM` | `1` (int) | TCP-style stream socket type |
| `SOCK_DGRAM` | `2` (int) | UDP-style datagram socket type (accepted; transport is the same loopback path) |
| `SOL_SOCKET` | `1` (int) | Socket-option level for `setsockopt`/`getsockopt` |
| `SO_REUSEADDR` | `2` (int) | Socket option (accepted, ignored) |
| `SO_KEEPALIVE` | `9` (int) | Socket option (accepted, ignored) |
| `IPPROTO_TCP` | `6` (int) | TCP protocol number |
| `IPPROTO_UDP` | `17` (int) | UDP protocol number |
| `TCP_NODELAY` | `1` (int) | TCP no-delay option (accepted, ignored) |
| `SHUT_RD` | `0` (int) | Shut down reading half |
| `SHUT_WR` | `1` (int) | Shut down writing half |
| `SHUT_RDWR` | `2` (int) | Shut down both halves |

Module-level exceptions: `error(OSError)`, `timeout(error)`, `herror(error)`,
`gaierror(error)` — all defined, though only `error` and `timeout` are
actually raised by this implementation.

## Functions

### `setdefaulttimeout(t)`

- **Signature:** `setdefaulttimeout(t)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `t` | float or None | required | Timeout in seconds applied to new sockets; `None` = no timeout |

- **Returns:** `None`
- **Errors:** none
- Stored in a mutable one-element list (`_DEFAULT_TIMEOUT`) so the default is
  visible to sockets constructed afterwards.

### `getdefaulttimeout()`

- **Signature:** `getdefaulttimeout()`
- **Parameters:** none
- **Returns:** the current default timeout (float) or `None`
- **Errors:** none

### `getaddrinfo(host, port, family=0, type=0, proto=0, flags=0)`

- **Signature:** `getaddrinfo(host, port, family=0, type=0, proto=0, flags=0)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `host` | str or None | required | Hostname/IP; empty or `None` maps to `'127.0.0.1'` |
  | `port` | int | required | Port number |
  | `family` | int | `0` | Ignored (loopback is always AF_INET) |
  | `type` | int | `0` | Socket type; `0` maps to `SOCK_STREAM` |
  | `proto` | int | `0` | Ignored; result always reports `IPPROTO_TCP` |
  | `flags` | int | `0` | Ignored |

- **Returns:** list with a single tuple `(AF_INET, type, IPPROTO_TCP, '', (addr, port))`
- **Errors:** none — no DNS lookup occurs, no `gaierror` is ever raised
- CPython-compatible shape, loopback-only semantics.

### `gethostname()`

- **Signature:** `gethostname()`
- **Parameters:** none
- **Returns:** `'root'` (str) — hard-coded
- **Errors:** none

### `gethostbyname(hostname)`

- **Signature:** `gethostbyname(hostname)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `hostname` | str | required | Ignored; every name resolves to loopback |

- **Returns:** `'127.0.0.1'` (str)
- **Errors:** none — no resolution failure possible

### `inet_aton(ip_string)`

- **Signature:** `inet_aton(ip_string)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `ip_string` | str | required | Dotted-quad IPv4 string, e.g. `'192.168.1.1'` |

- **Returns:** 4-byte `bytes` packing of the address
- **Errors:** propagates `ValueError` from `int()` if a part is not numeric

### `inet_ntoa(packed)`

- **Signature:** `inet_ntoa(packed)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `packed` | bytes-like | required | 4-byte packed IPv4 address |

- **Returns:** dotted-quad string
- **Errors:** none

### `create_connection(address, timeout=None, source_address=None)`

- **Signature:** `create_connection(address, timeout=None, source_address=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `address` | tuple `(host, port)` | required | Server to connect to |
  | `timeout` | float or None | `None` | Passed to `settimeout` on the new socket when not `None` |
  | `source_address` | tuple or None | `None` | **STUB** — accepted but ignored (no source binding on loopback) |

- **Returns:** a connected `socket` object
- **Errors:** `error` — propagates from `connect()` (e.g. "Connection refused: no server on port N")

## Classes

### `socket`

Loopback stream socket. State lives in the module-level `_SOCKS` registry
keyed by an integer slot id; the object itself only carries `_id`, `_family`,
`_type`, `_timeout`. Supports `with` (closes on exit).

Constructor: `socket(family=AF_INET, type=SOCK_STREAM, proto=0)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `family` | int | `AF_INET` | Address family (stored; loopback path is identical for all) |
| `type` | int | `SOCK_STREAM` | Socket type (stored) |
| `proto` | int | `0` | Protocol number (accepted, not stored/used) |

Allocates a new registry slot with `bound_port=None`, `listening=False`,
`connected_to=None`, empty `rx` buffer, empty `accept_queue`, `closed=False`,
and inherits the current default timeout.

#### `setsockopt(level, optname, value)`

- **Signature:** `setsockopt(level, optname, value)`
- **Parameters:** `level`, `optname`, `value` — all accepted and ignored
- **Returns:** `None`
- **Errors:** none
- **STUB** — no-op on loopback; no option state is kept.

#### `getsockopt(level, optname, buflen=None)`

- **Signature:** `getsockopt(level, optname, buflen=None)`
- **Parameters:** `level`, `optname`, `buflen` — all accepted and ignored
- **Returns:** `0` (int) — placeholder, regardless of option
- **Errors:** none
- **STUB** — returns a constant `0`.

#### `settimeout(t)`

- **Signature:** `settimeout(t)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `t` | float or None | required | Per-socket timeout in seconds; `None` = blocking-style default |

- **Returns:** `None`
- **Errors:** none
- Stored only; the loopback transport never actually blocks.

#### `gettimeout()`

- **Signature:** `gettimeout()`
- **Parameters:** none
- **Returns:** the socket's timeout (float) or `None`
- **Errors:** none

#### `setblocking(flag)`

- **Signature:** `setblocking(flag)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `flag` | bool | required | `True` → timeout `None`; `False` → timeout `0.0` |

- **Returns:** `None`
- **Errors:** none
- CPython-compatible mapping onto `settimeout`.

#### `fileno()`

- **Signature:** `fileno()`
- **Parameters:** none
- **Returns:** the socket's integer registry slot id (int)
- **Errors:** none
- This is the loopback slot id, not a real file descriptor.

#### `bind(address)`

- **Signature:** `bind(address)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `address` | tuple `(host, port)` | required | Only the port element is used; host is ignored |

- **Returns:** `None`
- **Errors:** `error('socket is closed')` if the socket was closed

#### `listen(backlog=1)`

- **Signature:** `listen(backlog=1)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `backlog` | int | `1` | Accepted; queue depth is not enforced |

- **Returns:** `None`
- **Errors:** `error('socket must be bound before listen()')` if `bind()` was not called
- Registers the socket in `_SERVERS` under its bound port.

#### `accept()`

- **Signature:** `accept()`
- **Parameters:** none
- **Returns:** tuple `(conn, address)` where `conn` is a new `socket` wrapping
  the pre-allocated peer slot and `address` is the placeholder `('127.0.0.1', 0)`
- **Errors:** `error('socket is not listening')` if not listening;
  `timeout('accept: no pending connections')` if the accept queue is empty
- Note: the returned socket is built with `object.__new__(socket)` so it wraps
  the peer slot without allocating a fresh registry entry.

#### `connect(address)`

- **Signature:** `connect(address)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `address` | tuple `(host, port)` | required | Only the port is used to look up the listening server |

- **Returns:** `None`
- **Errors:** `error('socket is closed')` if closed;
  `error('Connection refused: no server on port N')` if no socket is listening on the port;
  `error('Connection refused')` if the registered server is not listening
- Allocates the server-side connection slot immediately, so the server can
  `send()` back to the client before `accept()` is called; enqueues the peer
  slot in the server's accept queue.

#### `connect_ex(address)`

- **Signature:** `connect_ex(address)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `address` | tuple `(host, port)` | required | Forwarded to `connect()` |

- **Returns:** `0` on success; `111` (`ECONNREFUSED`) on any `error`
- **Errors:** none raised — exceptions from `connect()` are converted to the `111` sentinel

#### `send(data)`

- **Signature:** `send(data)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `data` | bytes-like | required | Appended verbatim to the peer's receive buffer |

- **Returns:** `len(data)` (int) — full send, never partial
- **Errors:** `error('send: socket is closed')`; `error('send: socket not connected')`;
  `error('send: peer is closed')`

#### `sendall(data)`

- **Signature:** `sendall(data)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `data` | bytes-like | required | Forwarded to `send()` |

- **Returns:** `None`
- **Errors:** same as `send()`
- Loopback send never truncates, so a single `send()` suffices.

#### `sendto(data, address)`

- **Signature:** `sendto(data, address)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `data` | bytes-like | required | Forwarded to `send()` |
  | `address` | tuple | required | Ignored (no datagram routing on loopback) |

- **Returns:** `len(data)` (int)
- **Errors:** same as `send()`

#### `recv(bufsize)`

- **Signature:** `recv(bufsize)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `bufsize` | int | required | Maximum bytes to return |

- **Returns:** up to `bufsize` bytes; `b''` on closed socket, when no data is
  pending, or when the peer is closed (loopback uses non-blocking-style
  semantics — it never waits for data)
- **Errors:** none — all edge cases return `b''`

#### `recv_into(buf, nbytes=None)`

- **Signature:** `recv_into(buf, nbytes=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `buf` | writable buffer | required | Destination; sliced assignment `buf[:n] = data` |
  | `nbytes` | int | `len(buf)` | Bytes to read |

- **Returns:** number of bytes written into `buf` (int)
- **Errors:** none (inherits `recv()` semantics)

#### `recvfrom(bufsize)`

- **Signature:** `recvfrom(bufsize)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `bufsize` | int | required | Forwarded to `recv()` |

- **Returns:** tuple `(data, ('127.0.0.1', 0))` — data plus a placeholder source address
- **Errors:** none

#### `shutdown(how)`

- **Signature:** `shutdown(how)`
- **Parameters:** `how` — accepted and ignored (may be `SHUT_RD`/`SHUT_WR`/`SHUT_RDWR`)
- **Returns:** `None`
- **Errors:** none
- **STUB** — no-op on loopback; the peer is not notified.

#### `close()`

- **Signature:** `close()`
- **Parameters:** none
- **Returns:** `None`
- **Errors:** none
- Marks the registry slot closed and unregisters the port from `_SERVERS`
  if this socket was the listening server for it.

#### `detach()`

- **Signature:** `detach()`
- **Parameters:** none
- **Returns:** the integer slot id that was detached (int)
- **Errors:** none
- Sets the object's id to `-1` afterwards; further use of the object will
  fail (a `KeyError` from the registry lookup).

#### `makefile(mode='rb', buffering=None)`

- **Signature:** `makefile(mode='rb', buffering=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `mode` | str | `'rb'` | Passed through to the file wrapper (binary read modes are what it implements) |
  | `buffering` | int or None | `None` | Accepted, ignored (buffering is fixed) |

- **Returns:** a `_SocketFile` — a minimal private file-like wrapper
  implementing `read(n=-1)`, `readline()`, `readlines()`, `write(data)`
  (encodes `str` as latin-1), `flush()`, `close()`, and context-manager
  support, with a small internal `bytearray` buffer
- **Errors:** none

#### `__enter__()` / `__exit__(*args)`

- Context-manager support: `__enter__` returns the socket; `__exit__` calls `close()`.

#### `__repr__()`

- Returns `'<socket fd={id} family={family} type={type}>'`.

## Example

Loopback client/server within one VM (the pattern the in-process registry
supports):

```python
import socket

srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.bind(('0.0.0.0', 8080))
srv.listen(1)

cli = socket.socket()
cli.connect(('127.0.0.1', 8080))
cli.sendall(b'hello')

conn, addr = srv.accept()      # addr is ('127.0.0.1', 0)
print(conn.recv(64))           # b'hello'
conn.send(b'hi back')
print(cli.recv(64))            # b'hi back'

cli.close(); conn.close(); srv.close()
```
