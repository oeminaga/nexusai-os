# `requests` — HTTP client API surface (offline/mocking stub)

- **Source:** `micropython_port/requests.py`
- **Import:** `import requests`
- **Native FFI:** none — pure Python (`HTTPBasicAuth.__call__` lazily imports `_base64_stub`, a pure-Python base64 shim; no actual encoding is performed)
- **Category:** Networking

## Overview

A lightweight re-implementation of the CPython `requests` API surface for the
MicroPython bare-metal port. No real network I/O exists here: every send/request
entry point raises `NotImplementedError` with a message pointing at
`Response.mock()`. The module exists to build request/response payloads and to
test HTTP-client code structures offline. Written under MicroPython constraints
(no `@property`, no `set()`, no `collections`, no `json` module — a private
recursive JSON parser/serializer is included). Notable CPython differences:
`Response.ok`, `Response.text`, `Response.content`, `Response.json` are plain
methods (not properties), and `Session.request` and friends are stubs.

## Constants and module variables

None. (Private builtins are aliased as `_bstr`, `_blist`, etc. for speed; the
`adapters` namespace class carries `DEFAULT_RETRIES = 0`.)

## Functions

### `request(method, url, **kwargs)`
- **Signature:** `request(method, url, **kwargs)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `method` | str | — | HTTP method name (e.g. `'GET'`); accepted but never used |
  | `url` | str | — | Request URL; accepted but never used |
  | `**kwargs` | — | — | Absorbed and ignored |
- **Returns:** nothing — always raises
- **Errors:** **STUB** — raises `NotImplementedError` ("HTTP networking
  unavailable on bare-metal NexusAI OS. Use requests.Response.mock() to build
  test response objects.")

### `get(url, params=None, **kwargs)`
- **Signature:** `get(url, params=None, **kwargs)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `url` | str | — | Request URL; accepted but never used |
  | `params` | dict \| None | `None` | Query parameters; accepted but never used |
  | `**kwargs` | — | — | Absorbed and ignored |
- **Returns:** nothing — always raises
- **Errors:** **STUB** — raises `NotImplementedError` ("HTTP GET unavailable on
  bare-metal NexusAI OS.")

### `post(url, data=None, json=None, **kwargs)`
- **Signature:** `post(url, data=None, json=None, **kwargs)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `url` | str | — | Request URL; accepted but never used |
  | `data` | str \| dict \| None | `None` | Request body; accepted but never used |
  | `json` | any \| None | `None` | JSON body object; accepted but never used |
  | `**kwargs` | — | — | Absorbed and ignored |
- **Returns:** nothing — always raises
- **Errors:** **STUB** — raises `NotImplementedError` ("HTTP POST unavailable on
  bare-metal NexusAI OS.")

### `put(url, data=None, **kwargs)`
- **Signature:** `put(url, data=None, **kwargs)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `url` | str | — | Request URL; accepted but never used |
  | `data` | str \| dict \| None | `None` | Request body; accepted but never used |
  | `**kwargs` | — | — | Absorbed and ignored |
- **Returns:** nothing — always raises
- **Errors:** **STUB** — raises `NotImplementedError` ("HTTP PUT unavailable on
  bare-metal NexusAI OS.")

### `patch(url, data=None, **kwargs)`
- **Signature:** `patch(url, data=None, **kwargs)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `url` | str | — | Request URL; accepted but never used |
  | `data` | str \| dict \| None | `None` | Request body; accepted but never used |
  | `**kwargs` | — | — | Absorbed and ignored |
- **Returns:** nothing — always raises
- **Errors:** **STUB** — raises `NotImplementedError` ("HTTP PATCH unavailable
  on bare-metal NexusAI OS.")

### `delete(url, **kwargs)`
- **Signature:** `delete(url, **kwargs)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `url` | str | — | Request URL; accepted but never used |
  | `**kwargs` | — | — | Absorbed and ignored |
- **Returns:** nothing — always raises
- **Errors:** **STUB** — raises `NotImplementedError` ("HTTP DELETE unavailable
  on bare-metal NexusAI OS.")

### `head(url, **kwargs)`
- **Signature:** `head(url, **kwargs)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `url` | str | — | Request URL; accepted but never used |
  | `**kwargs` | — | — | Absorbed and ignored |
- **Returns:** nothing — always raises
- **Errors:** **STUB** — raises `NotImplementedError` ("HTTP HEAD unavailable on
  bare-metal NexusAI OS.")

### `options(url, **kwargs)`
- **Signature:** `options(url, **kwargs)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `url` | str | — | Request URL; accepted but never used |
  | `**kwargs` | — | — | Absorbed and ignored |
- **Returns:** nothing — always raises
- **Errors:** **STUB** — raises `NotImplementedError` ("HTTP OPTIONS unavailable
  on bare-metal NexusAI OS.")

## Classes

### Exception hierarchy

All exceptions are plain `Exception` subclasses providing the CPython
`requests` exception taxonomy (usable with `except requests.HTTPError`, etc.):

| Class | Base | Meaning |
|---|---|---|
| `RequestException` | `Exception` | Base for all requests errors |
| `HTTPError` | `RequestException` | HTTP error status (raised by `Response.raise_for_status()`) |
| `ConnectionError` | `RequestException` | Connection failure |
| `ProxyError` | `ConnectionError` | Proxy failure |
| `SSLError` | `ConnectionError` | TLS/SSL failure |
| `Timeout` | `ConnectionError` | Generic timeout |
| `ConnectTimeout` | `Timeout` | Connection-phase timeout |
| `ReadTimeout` | `Timeout` | Read-phase timeout |
| `URLRequired` | `RequestException` | Missing URL |
| `TooManyRedirects` | `RequestException` | Redirect limit exceeded |
| `MissingSchema` | `URLRequired` | URL missing a schema |
| `InvalidSchema` | `URLRequired` | Unsupported URL schema |
| `InvalidURL` | `URLRequired` | Malformed URL |
| `InvalidHeader` | `RequestException` | Malformed header |
| `ChunkedEncodingError` | `RequestException` | Chunked-transfer decoding failure |
| `ContentDecodingError` | `RequestException` | Content decoding failure |
| `StreamConsumedError` | `RequestException` | Stream already consumed |

### `exceptions` (namespace class)

A plain class whose attributes mirror the exception classes above, providing
the `requests.exceptions.X` access pattern. Exposes: `RequestException`,
`HTTPError`, `ConnectionError`, `ProxyError`, `SSLError`, `Timeout`,
`ConnectTimeout`, `ReadTimeout`, `URLRequired`, `TooManyRedirects`,
`MissingSchema`, `InvalidSchema`, `InvalidURL`, `InvalidHeader`,
`ChunkedEncodingError`. (`ContentDecodingError` and `StreamConsumedError` are
defined but intentionally not re-exported in this namespace.)

### `PreparedRequest`

Mutable request structure used to assemble method/url/headers/body offline.

- **Constructor:** `PreparedRequest()`
- **Parameters:** none. Initializes `method = None`, `url = None`,
  `headers = {}`, `body = None`.

#### `prepare_url(url, params)`
- **Signature:** `prepare_url(url, params)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `url` | str | — | Base URL; coerced with `str()` |
  | `params` | dict \| None | — | Query parameters; if truthy, appended as `k=v` pairs joined with `&`, prefixed with `?` (or `&` if the URL already contains `?`) |
- **Returns:** `None` (sets `self.url`)
- **Errors:** none

#### `prepare_body(data=None, files=None, json=None)`
- **Signature:** `prepare_body(data=None, files=None, json=None)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `data` | str \| dict \| any \| None | `None` | Body source. `json` wins if not `None`; otherwise a `str` is used verbatim, a `dict` is form-encoded (`k=v` joined with `&`), anything else is `str()`-coerced. If both are `None`, body is set to `None` |
  | `files` | — | `None` | Accepted but ignored (no multipart support) |
  | `json` | any \| None | `None` | If not `None`, serialized with the module's private JSON dumper and stored as the body |
- **Returns:** `None` (sets `self.body`)
- **Errors:** none

#### `prepare_headers(headers)`
- **Signature:** `prepare_headers(headers)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `headers` | dict \| None | — | Stored as `self.headers` (`{}` if falsy) |
- **Returns:** `None`
- **Errors:** none

#### `__repr__()`
- **Signature:** `__repr__()`
- **Returns:** `str` — `'PreparedRequest(<method> <url>)'`.

### `Response`

An HTTP response object, constructible directly for test mocking. Defaults:
`status_code = 200`, `url = ''`, `headers = {}`, `encoding = 'utf-8'`,
`elapsed = None`, `history = []`, `request = None`, `reason = 'OK'`,
`cookies = {}`, internal content `b''`.

- **Constructor:** `Response()`
- **Parameters:** none.

#### `mock(status_code=200, json_body=None, text_body='', url='', headers=None)` (static factory)
- **Signature:** `mock(status_code=200, json_body=None, text_body='', url='', headers=None)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `status_code` | int | `200` | HTTP status code |
  | `json_body` | any \| None | `None` | If not `None`, body is the private-JSON serialization of this object |
  | `text_body` | str | `''` | Plain-text body (used only when `json_body` is `None`) |
  | `url` | str | `''` | Response URL |
  | `headers` | dict \| None | `None` | Response headers |
- **Returns:** `Response` — a populated mock response (`reason` filled from the status-code table).
- **Errors:** none
- Note: defined without `self`, so it must be called on the class
  (`Response.mock(...)`), not on an instance.

#### `_from_values(status_code, body, headers=None, url='')` (private helper, documented for completeness)
Convenience constructor used by `mock`: sets status, url, headers (bytes body
used as-is, otherwise `.encode('utf-8')`), and derives `reason`.

#### `ok()`
- **Signature:** `ok()`
- **Returns:** `bool` — `True` when `status_code < 400`. (Method, not a property, unlike CPython `requests`.)
- **Errors:** none

#### `raise_for_status()`
- **Signature:** `raise_for_status()`
- **Returns:** `None` when `status_code < 400`.
- **Errors:** raises `HTTPError` with message `'<code> Client/Server Error: <reason> for url: <url>'` when `status_code >= 400`.

#### `text()`
- **Signature:** `text()`
- **Returns:** `str` — `self._content` decoded with `self.encoding` (default
  `'utf-8'`) using `'replace'` error handling. (Method, not a property.)
- **Errors:** none

#### `content()`
- **Signature:** `content()`
- **Returns:** `bytes` — the raw body. (Method, not a property.)
- **Errors:** none

#### `json()`
- **Signature:** `json()`
- **Returns:** parsed object — runs `text()` through the module's private
  best-effort JSON parser (flat objects/arrays; handles nested objects/arrays,
  strings with `\\n`/`\\r`/`\\t`/`\\"`/`\\\\` escapes, ints/floats, `null`/`true`/`false`).
- **Errors:** malformed JSON may surface `ValueError` from the scalar-parsing
  path or mis-parse silently (best-effort parser; no strict error taxonomy).

#### `iter_content(chunk_size=1)`
- **Signature:** `iter_content(chunk_size=1)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `chunk_size` | int | `1` | Byte count per yielded chunk |
- **Returns:** generator of `bytes` slices over the body.
- **Errors:** none

#### `iter_lines(chunk_size=512, decode_unicode=False)`
- **Signature:** `iter_lines(chunk_size=512, decode_unicode=False)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `chunk_size` | int | `512` | Ignored — lines are split from the whole decoded text |
  | `decode_unicode` | bool | `False` | Ignored — output is always `str` |
- **Returns:** generator of non-empty lines from `text().split('\n')` (blank lines skipped).
- **Errors:** none

#### `__bool__()` / `__repr__()`
- `bool(response)` returns `self.ok()`; `repr` returns `'<Response [<status_code>]>'`.

### `AuthBase`

Base class for auth callables.

- **Constructor:** `AuthBase()` — no parameters.
- **`__call__(r)`**: identity — returns `r` unchanged. Signature `__call__(self, r)`.

### `HTTPBasicAuth`

- **Constructor:** `HTTPBasicAuth(username, password)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `username` | str | — | Coerced with `str()` and stored on `self.username` |
  | `password` | str | — | Coerced with `str()` and stored on `self.password` |
- **`__call__(r)`**: returns `r` after setting
  `r.headers['Authorization'] = 'Basic <encoded:<username>:<password>>'`. Note:
  no actual base64 encoding is performed — the placeholder embeds the raw
  credentials (marked "bare-metal: store as header stub, no actual encoding";
  `_base64_stub` is imported but unused for encoding). A real wire send would
  leak credentials if used as-is.
- **Errors:** none

### `HTTPDigestAuth`

- **Constructor:** `HTTPDigestAuth(username, password)` — stores coerced
  `username`/`password`.
- **STUB**: no `__call__` override — instances are not callable; digest
  handshake is unimplemented.

### `BearerTokenAuth`

- **Constructor:** `BearerTokenAuth(token)` — stores `str(token)` on `self.token`.
- **`__call__(r)`**: returns `r` after setting `r.headers['Authorization'] = 'Bearer ' + token`.
- **Errors:** none

### `auth` (namespace class)

Plain class re-exporting `AuthBase`, `HTTPBasicAuth`, `HTTPDigestAuth`,
`BearerTokenAuth` for the `requests.auth.X` access pattern.

### `BaseAdapter`

- **Constructor:** `BaseAdapter()` — no parameters.
- **`send(request, **kwargs)`**: **STUB** — raises `NotImplementedError`
  ("HTTP adapters cannot send on bare-metal NexusAI OS.").
- **`close()`**: no-op.

### `HTTPAdapter`

- **Constructor:** `HTTPAdapter(max_retries=0, pool_connections=10, pool_maxsize=10)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `max_retries` | int | `0` | Stored on `self.max_retries`; never exercised (no send path) |
  | `pool_connections` | int | `10` | Stored on `self.pool_connections` (cosmetic) |
  | `pool_maxsize` | int | `10` | Stored on `self.pool_maxsize` (cosmetic) |
- No `send` override — inherits `BaseAdapter.send` (raises `NotImplementedError).

### `adapters` (namespace class)

Plain class re-exporting `BaseAdapter`, `HTTPAdapter`, and
`DEFAULT_RETRIES = 0` for the `requests.adapters.X` access pattern.

### `Session`

HTTP session object. All send paths are stubs; mounting, header/option state,
and request preparation work offline.

- **Constructor:** `Session()`
- **Parameters:** none. Initializes `headers = {'User-Agent': 'python-requests/2.31.0 NexusAI OS'}`,
  `auth = None`, `proxies = {}`, `params = {}`, `stream = False`,
  `verify = True`, `cert = None`, `cookies = {}`, `max_redirects = 30`, and
  `_adapters = [('https://', HTTPAdapter()), ('http://', HTTPAdapter())]`.

#### `mount(prefix, adapter)`
- **Signature:** `mount(prefix, adapter)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `prefix` | str | — | URL prefix (e.g. `'https://'`) |
  | `adapter` | BaseAdapter | — | Inserted at the front of the adapter list |
- **Returns:** `None`
- **Errors:** none

#### `request(method, url, **kwargs)`
- **Signature:** `request(method, url, **kwargs)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `method` | str | — | HTTP method; accepted but never used |
  | `url` | str | — | Request URL; accepted but never used |
  | `**kwargs` | — | — | Absorbed and ignored |
- **Returns:** nothing — always raises
- **Errors:** **STUB** — raises `NotImplementedError` (message points to
  `Response.mock()` for building test responses).

#### `get(url, **kwargs)` / `post(url, **kwargs)` / `put(url, **kwargs)` / `patch(url, **kwargs)` / `delete(url, **kwargs)` / `head(url, **kwargs)` / `options(url, **kwargs)`
- **Signature:** one per HTTP verb, e.g. `get(self, url, **kwargs)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `url` | str | — | Request URL |
  | `**kwargs` | — | — | Forwarded to `self.request()` (and therefore ignored) |
- **Returns:** nothing — always raises
- **Errors:** **STUB** — each forwards to `Session.request`, which raises
  `NotImplementedError`.

#### `prepare_request(req)`
- **Signature:** `prepare_request(req)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `req` | object | — | Object with optional attributes `method`, `url`, `params`, `headers`, `data`, `json`; missing attributes are treated as absent via `hasattr` checks |
- **Returns:** `PreparedRequest` — method/url/headers/body populated from `req` via the `PreparedRequest.prepare_*` helpers.
- **Errors:** none

#### `send(prepared_request, **kwargs)`
- **Signature:** `send(prepared_request, **kwargs)`
- **Parameters:** | Name | Type | Default | Description |
  |---|---|---|---|
  | `prepared_request` | PreparedRequest | — | Accepted but never used |
  | `**kwargs` | — | — | Absorbed and ignored |
- **Returns:** nothing — always raises
- **Errors:** **STUB** — raises `NotImplementedError` ("HTTP networking
  unavailable on bare-metal NexusAI OS.").

#### `close()` / `__enter__()` / `__exit__(*_)`
- `close()` is a no-op; the class supports `with Session() as s:` (enter returns
  self, exit calls `close()`).

## Example

Build and inspect a request/response offline (real HTTP always raises):

```python
import requests

s = requests.Session()
req = type('R', (), {'method': 'GET', 'url': 'http://api.local/pts',
                     'params': {'limit': 10}})()
p = s.prepare_request(req)
print(p)                     # PreparedRequest(GET http://api.local/pts?limit=10)

resp = requests.Response.mock(status_code=200, json_body={'ok': True})
print(resp.ok())             # True
print(resp.json())           # {'ok': True}

try:
    requests.get('http://example.com')
except NotImplementedError as e:
    print(e)                 # HTTP GET unavailable on bare-metal NexusAI OS.
```
