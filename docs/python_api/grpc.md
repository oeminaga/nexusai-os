# `grpc` — gRPC client/server API shim for offline use on bare metal

> **Status (2026-09-29):** every unary call raises `RpcError` (network unavailable) because Python has no bridge to the console `grpc call` command. Use `grpc call` at the console.

- **Source:** `micropython_port/grpc.py`
- **Import:** `import grpc`
- **Native FFI:** `_os` (optional — imported as `_os`; used only for the `grpc call` shell bridge in `_invoke_unary_unary`)
- **Category:** Networking

## Overview

A lightweight, pure-Python re-implementation of the `grpc` Python API surface
(MicroPython-compatible: no `@property`, no `set()`, no `collections`). The
module exists for offline proto-message construction and API-surface testing;
there is no gRPC wire stack on-device. Real network operations raise
`NotImplementedError` or `RpcError`. The one live path is
`_MethodStub.__call__` for `unary_unary` methods, which serializes the request
to bytes, writes it to `/tmp/gq`, and invokes the kernel console command
`grpc call <target> <method> /tmp/gq /tmp/gs` via a Python-to-console bridge that does not exist on this image, then reads the
response back from `/tmp/gs`. All other RPC kinds (`unary_stream`,
`stream_unary`, `stream_stream`) always fail with `RpcError`, and the `Server`
class is non-functional (all listen/start methods raise). Differs from CPython
`grpc`: `Channel` never connects (always `SHUTDOWN`), interceptors are
pass-through, credentials objects carry no real material, and `Future` is a
simplified single-shot container.

## Constants and module variables

| Name | Value / Type | Meaning |
|------|--------------|---------|
| `__version__` | `'1.59.0'` (str) | Reported grpcio API version this shim mimics. |
| `StatusCode.OK` … `StatusCode.UNAUTHENTICATED` | `_Code` instances, codes 0–16 | gRPC status codes (`OK`, `CANCELLED`, `UNKNOWN`, `INVALID_ARGUMENT`, `DEADLINE_EXCEEDED`, `NOT_FOUND`, `ALREADY_EXISTS`, `PERMISSION_DENIED`, `RESOURCE_EXHAUSTED`, `FAILED_PRECONDITION`, `ABORTED`, `OUT_OF_RANGE`, `UNIMPLEMENTED`, `INTERNAL`, `UNAVAILABLE`, `DATA_LOSS`, `UNAUTHENTICATED`). Each has `.value == (int_code, name)` and `.name`. |
| `ChannelConnectivity.IDLE` / `CONNECTING` / `READY` / `TRANSIENT_FAILURE` / `SHUTDOWN` | str (the same uppercase strings) | Connectivity-state enum. |
| `ChannelOptions.SINGLE_THREADED_UNARY_STREAM` | `'grpc.single_threaded_unary_stream'` | Channel option key constants. |
| `ChannelOptions.MAX_SEND_MESSAGE_LENGTH` | `'grpc.max_send_message_length'` | Channel option key constants. |
| `ChannelOptions.MAX_RECEIVE_MESSAGE_LENGTH` | `'grpc.max_receive_message_length'` | Channel option key constants. |
| `ChannelOptions.ENABLE_RETRIES` | `'grpc.enable_retries'` | Channel option key constants. |
| `ChannelOptions.MAX_CONNECTION_AGE_MS` | `'grpc.max_connection_age_ms'` | Channel option key constants. |
| `ChannelOptions.KEEPALIVE_TIME_MS` | `'grpc.keepalive_time_ms'` | Channel option key constants. |
| `ChannelOptions.KEEPALIVE_TIMEOUT_MS` | `'grpc.keepalive_timeout_ms'` | Channel option key constants. |
| `Compression.NoCompression` / `Deflate` / `Gzip` | str (the same names) | Compression enum. |

Module-internal (not public, listed for understanding): `_REQ_PATH =
'/tmp/gq'`, `_RESP_PATH = '/tmp/gs'` — the request/response file paths used by
the a Python-to-console bridge that does not exist on this image bridge.

## Functions

### `ssl_channel_credentials(root_certificates=None, private_key=None, certificate_chain=None)`
- **Signature:** `ssl_channel_credentials(root_certificates=None, private_key=None, certificate_chain=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `root_certificates` | bytes / None | `None` | PEM root certs — accepted but not stored. |
  | `private_key` | bytes / None | `None` | Client private key — accepted but not stored. |
  | `certificate_chain` | bytes / None | `None` | Client cert chain — accepted but not stored. |

- **Returns:** `ChannelCredentials` — placeholder `{'type': 'ssl'}`; carries no real material.
- **Errors:** None.
- Stub credential factory: all arguments are discarded.

### `local_channel_credentials(local_connect_type=None)`
- **Signature:** `local_channel_credentials(local_connect_type=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `local_connect_type` | any / None | `None` | Local connect type — accepted but not stored. |

- **Returns:** `ChannelCredentials` — placeholder `{'type': 'local'}`.
- **Errors:** None.
- Stub credential factory.

### `composite_channel_credentials(channel_credentials, *call_credentials)`
- **Signature:** `composite_channel_credentials(channel_credentials, *call_credentials)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `channel_credentials` | ChannelCredentials | — | Base channel credentials — discarded. |
  | `*call_credentials` | CallCredentials | — | Call credentials to compose — discarded. |

- **Returns:** `ChannelCredentials` — placeholder `{'type': 'composite'}`.
- **Errors:** None.
- Stub credential factory.

### `composite_call_credentials(*call_credentials)`
- **Signature:** `composite_call_credentials(*call_credentials)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `*call_credentials` | CallCredentials | — | Credentials to compose — discarded. |

- **Returns:** `CallCredentials` — empty (no plugin retained).
- **Errors:** None.
- Stub credential factory.

### `metadata_call_credentials(metadata_plugin, name=None)`
- **Signature:** `metadata_call_credentials(metadata_plugin, name=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `metadata_plugin` | AuthMetadataPlugin | — | Plugin retained in `._plugin`. |
  | `name` | str / None | `None` | Plugin name — accepted but not stored. |

- **Returns:** `CallCredentials` wrapping `metadata_plugin`.
- **Errors:** None.

### `access_token_call_credentials(access_token)`
- **Signature:** `access_token_call_credentials(access_token)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `access_token` | str | — | OAuth2 access token — discarded. |

- **Returns:** `CallCredentials` — empty (no plugin retained).
- **Errors:** None.
- Stub credential factory; the token is not stored.

### `ssl_server_credentials(private_key_certificate_chain_pairs, root_certificates=None, require_client_auth=False)`
- **Signature:** `ssl_server_credentials(private_key_certificate_chain_pairs, root_certificates=None, require_client_auth=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `private_key_certificate_chain_pairs` | iterable of (key, chain) pairs | — | Server key/cert pairs — discarded. |
  | `root_certificates` | bytes / None | `None` | Root certs for client verification — discarded. |
  | `require_client_auth` | bool | `False` | Whether client auth is required — discarded. |

- **Returns:** `ServerCredentials` — placeholder `{'type': 'ssl'}`.
- **Errors:** None.
- Stub credential factory.

### `insecure_channel_credentials()`
- **Signature:** `insecure_channel_credentials()`
- **Parameters:** None.
- **Returns:** `ChannelCredentials` — placeholder `{'type': 'insecure'}`.
- **Errors:** None.
- Non-standard convenience factory (no CPython grpcio equivalent in this exact form).

### `insecure_channel(target, options=None, compression=None, interceptors=None)`
- **Signature:** `insecure_channel(target, options=None, compression=None, interceptors=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `target` | str | — | Server address, e.g. `'host:port'` — stored but never connected. |
  | `options` | list / None | `None` | Channel options — stored verbatim. |
  | `compression` | Compression / None | `None` | Compression setting — accepted, discarded. |
  | `interceptors` | list / None | `None` | Client interceptors — accepted, discarded. |

- **Returns:** `Channel`.
- **Errors:** None.
- The returned channel is never connected (`connectivity_state` stays `SHUTDOWN`).

### `secure_channel(target, credentials, options=None, compression=None, interceptors=None)`
- **Signature:** `secure_channel(target, credentials, options=None, compression=None, interceptors=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `target` | str | — | Server address — stored but never connected. |
  | `credentials` | ChannelCredentials | — | Stored on the channel; never used for a handshake. |
  | `options` | list / None | `None` | Channel options — stored verbatim. |
  | `compression` | Compression / None | `None` | Discarded. |
  | `interceptors` | list / None | `None` | Discarded. |

- **Returns:** `Channel`.
- **Errors:** None.

### `local_channel(target, options=None, channel_credentials=None, interceptors=None)`
- **Signature:** `local_channel(target, options=None, channel_credentials=None, interceptors=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `target` | str | — | Local server address — stored but never connected. |
  | `options` | list / None | `None` | Channel options — stored verbatim. |
  | `channel_credentials` | ChannelCredentials / None | `None` | Discarded. |
  | `interceptors` | list / None | `None` | Discarded. |

- **Returns:** `Channel`.
- **Errors:** None.

### `server(thread_pool=None, handlers=None, interceptors=None, options=None, maximum_concurrent_rpcs=None, compression=None)`
- **Signature:** `server(thread_pool=None, handlers=None, interceptors=None, options=None, maximum_concurrent_rpcs=None, compression=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `thread_pool` | any / None | `None` | Executor — accepted, discarded (no threads on-device). |
  | `handlers` | list / None | `None` | Generic RPC handlers — stored. |
  | `interceptors` | list / None | `None` | Server interceptors — stored. |
  | `options` | list / None | `None` | Server options — stored. |
  | `maximum_concurrent_rpcs` | int / None | `None` | Limit — accepted, discarded. |
  | `compression` | Compression / None | `None` | Discarded. |

- **Returns:** `Server` — non-functional; see class docs.
- **Errors:** None (but `Server.start`/`add_*_port` raise).

### `intercept_channel(channel, *interceptors)`
- **Signature:** `intercept_channel(channel, *interceptors)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `channel` | Channel | — | Channel to wrap — returned unchanged. |
  | `*interceptors` | client interceptors | — | Ignored. |

- **Returns:** the same `Channel` object (pass-through on bare metal).
- **Errors:** None.
- Interceptors are not applied; behavior intentionally differs from CPython grpcio.

### `channel_ready_future(channel)`
- **Signature:** `channel_ready_future(channel)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `channel` | Channel | — | Channel that will never become ready. |

- **Returns:** `Future` already completed with an `RpcError` exception (`"Channel not ready (no network)"`).
- **Errors:** None at call time; `future.result()` raises `RpcError`.

### `experimental_wait_for_channel_ready(channel, timeout=None)`
- **Signature:** `experimental_wait_for_channel_ready(channel, timeout=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `channel` | Channel | — | Channel that will never become ready. |
  | `timeout` | any / None | `None` | Ignored. |

- **Returns:** Never returns normally.
- **Errors:** Raises `RpcError("Channel not ready: network unavailable on bare-metal NexusAI OS")`.

### `unary_unary_rpc_method_handler(behavior, request_deserializer=None, response_serializer=None)`
- **Signature:** `unary_unary_rpc_method_handler(behavior, request_deserializer=None, response_serializer=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `behavior` | callable | — | RPC implementation — stored as `.unary_unary`. |
  | `request_deserializer` | callable / None | `None` | Accepted but not stored. |
  | `response_serializer` | callable / None | `None` | Accepted but not stored. |

- **Returns:** handler object with `request_streaming=False`, `response_streaming=False`, `.unary_unary=behavior`, and `unary_stream`/`stream_unary`/`stream_stream` set to `None`.
- **Errors:** None.

### `unary_stream_rpc_method_handler(behavior, **kwargs)`
- **Signature:** `unary_stream_rpc_method_handler(behavior, **kwargs)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `behavior` | callable | — | RPC implementation — stored as `.unary_stream`. |
  | `**kwargs` | — | — | Ignored. |

- **Returns:** handler object with `request_streaming=False`, `response_streaming=True`, `.unary_stream=behavior`, other method slots `None`.
- **Errors:** None.

### `stream_unary_rpc_method_handler(behavior, **kwargs)`
- **Signature:** `stream_unary_rpc_method_handler(behavior, **kwargs)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `behavior` | callable | — | RPC implementation — stored as class attribute `.stream_unary`. |
  | `**kwargs` | — | — | Ignored. |

- **Returns:** handler object (class-based; `behavior` is a class attribute, not bound in `__init__`) with `request_streaming=True`, `response_streaming=False`, `.stream_unary=behavior`, other method slots `None`.
- **Errors:** None.

### `stream_stream_rpc_method_handler(behavior, **kwargs)`
- **Signature:** `stream_stream_rpc_method_handler(behavior, **kwargs)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `behavior` | callable | — | RPC implementation — stored as class attribute `.stream_stream`. |
  | `**kwargs` | — | — | Ignored. |

- **Returns:** handler object (class-based; `behavior` is a class attribute, not bound in `__init__`) with `request_streaming=True`, `response_streaming=True`, `.stream_stream=behavior`, other method slots `None`.
- **Errors:** None.

### `method_service_handler(methods_and_handlers)`
- **Signature:** `method_service_handler(methods_and_handlers)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `methods_and_handlers` | dict | — | Method-name → handler mapping. |

- **Returns:** the same `methods_and_handlers` object unchanged.
- **Errors:** None.
- Identity function; no `ServiceRpcHandler` wrapper is built.

## Classes

### `StatusCode`
Enum-like container of 17 `_Code` instances (module-level constants, see table
above). Not intended for instantiation. Each member has `.value == (int, name)`
and `.name`.

**Public members:** `OK`(0), `CANCELLED`(1), `UNKNOWN`(2), `INVALID_ARGUMENT`(3),
`DEADLINE_EXCEEDED`(4), `NOT_FOUND`(5), `ALREADY_EXISTS`(6), `PERMISSION_DENIED`(7),
`RESOURCE_EXHAUSTED`(8), `FAILED_PRECONDITION`(9), `ABORTED`(10), `OUT_OF_RANGE`(11),
`UNIMPLEMENTED`(12), `INTERNAL`(13), `UNAVAILABLE`(14), `DATA_LOSS`(15),
`UNAUTHENTICATED`(16).

### `_Code` (internal helper, shown for understanding)
Constructor `_Code(code, name)`; `repr()` renders as `StatusCode.<NAME>`. Not
part of the public API.

### `RpcError(Exception)`
Base RPC error.

Constructor: `RpcError(code=None, details='')`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `code` | StatusCode / None | `None` | Error status; defaults to `StatusCode.UNAVAILABLE` when `None`. |
| `details` | str | `''` | Human-readable error text; also the exception message. |

Public methods:

#### `code()`
- **Signature:** `code()`
- **Returns:** `StatusCode` of the error.
- **Errors:** None.

#### `details()`
- **Signature:** `details()`
- **Returns:** `str` error details.
- **Errors:** None.

#### `trailing_metadata()`
- **Signature:** `trailing_metadata()`
- **Returns:** `[]` (always empty — no metadata on bare metal).
- **Errors:** None.

#### `initial_metadata()`
- **Signature:** `initial_metadata()`
- **Returns:** `[]` (always empty).
- **Errors:** None.

### `FutureTimeoutError(RpcError)`
Subclass of `RpcError` with no additional members; used as a marker exception.

### `FutureCancelledError(RpcError)`
Subclass of `RpcError` with no additional members; used as a marker exception.

### `FutureNotDoneError(Exception)`
Plain `Exception` subclass (not an `RpcError`); raised by `Future.result()` when
the future is not yet completed.

### `AuthMetadataContext`
Constructor: `AuthMetadataContext(service_url='', method_name='')`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `service_url` | str | `''` | URL of the service being called. |
| `method_name` | str | `''` | Name of the RPC method. |

Attributes `service_url` and `method_name` are stored as plain attributes. No
methods.

### `AuthMetadataPlugin`
Constructor: default (no parameters).

#### `__call__(context, callback)`
- **Signature:** `__call__(context, callback)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `context` | AuthMetadataContext | — | Call context (ignored). |
  | `callback` | callable | — | Invoked as `callback([], None)`. |

- **Returns:** None.
- **Errors:** None.
- Base implementation supplies empty metadata; subclasses would override.

### `AuthMetadataPluginCredentials`
Constructor: `AuthMetadataPluginCredentials(plugin)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `plugin` | AuthMetadataPlugin | — | Plugin retained in `._plugin`. |

No public methods. Opaque credentials holder.

### `ChannelConnectivity`
Container class of five string constants: `IDLE`, `CONNECTING`, `READY`,
`TRANSIENT_FAILURE`, `SHUTDOWN` (each the same uppercase string). Not
instantiable for any practical purpose.

### `ChannelOptions`
Container class of channel-option key string constants (see constants table).
No behavior.

### `Compression`
Container class of three string constants: `NoCompression`, `Deflate`, `Gzip`.
No behavior.

### `ChannelCredentials`
Constructor: `ChannelCredentials(_creds_data=None)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `_creds_data` | dict / None | `None` | Stored in `._data` (empty dict when `None`). |

No public methods. Opaque placeholder; note the leading-underscore parameter
name differs from CPython grpcio.

### `CallCredentials`
Constructor: `CallCredentials(_plugin=None)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `_plugin` | any / None | `None` | Stored in `._plugin`. |

No public methods. Opaque placeholder.

### `ServerCredentials`
Constructor: `ServerCredentials(_data=None)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `_data` | any / None | `None` | Stored in `._data` (empty dict when falsy). |

No public methods. Opaque placeholder.

### `Future`
Simplified single-shot future (not thread-safe, no timers).

Constructor: `Future(result=None, exception=None)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `result` | any / None | `None` | Initial result value. |
| `exception` | Exception / None | `None` | Initial exception. |

The future starts done iff `result is not None or exception is not None`.
Note the difference from CPython grpcio: a `result=None` future starts
*not* done.

Public methods:

#### `result(timeout=None)`
- **Signature:** `result(timeout=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `timeout` | any / None | `None` | Ignored (no blocking wait). |

- **Returns:** the result value.
- **Errors:** Raises `FutureNotDoneError` if not done; re-raises the stored exception if one is set.

#### `set_result(value)`
- **Signature:** `set_result(value)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `value` | any | — | Result to store. |

- **Returns:** None.
- **Errors:** None.
- Marks the future done and invokes all registered done-callbacks with the future.

#### `set_exception(exc)`
- **Signature:** `set_exception(exc)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `exc` | Exception | — | Exception to store. |

- **Returns:** None.
- **Errors:** None.
- Marks the future done and invokes all registered done-callbacks.

#### `exception(timeout=None)`
- **Signature:** `exception(timeout=None)`
- **Returns:** the stored exception, or `None`.
- **Errors:** None. (`timeout` ignored.)

#### `cancelled()`
- **Signature:** `cancelled()`
- **Returns:** `bool` — whether `cancel()` was called.
- **Errors:** None.

#### `done()`
- **Signature:** `done()`
- **Returns:** `bool` — completion state.
- **Errors:** None.

#### `running()`
- **Signature:** `running()`
- **Returns:** `bool` — `True` while not done.
- **Errors:** None.

#### `add_done_callback(fn)`
- **Signature:** `add_done_callback(fn)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `fn` | callable | — | Callback taking the future; appended to the list. Not invoked retroactively if already done. |

- **Returns:** None.
- **Errors:** None.

#### `cancel()`
- **Signature:** `cancel()`
- **Returns:** `True` always.
- **Errors:** None.
- Only sets the `_cancelled` flag; does not transition done state (differs from CPython).

#### `traceback(timeout=None)`
- **Signature:** `traceback(timeout=None)`
- **Returns:** `None` always.
- **Errors:** None.

#### `initial_metadata()`
- **Signature:** `initial_metadata()`
- **Returns:** `[]` always.
- **Errors:** None.

#### `trailing_metadata()`
- **Signature:** `trailing_metadata()`
- **Returns:** `[]` always.
- **Errors:** None.

#### `code()`
- **Signature:** `code()`
- **Returns:** `StatusCode.OK` always.
- **Errors:** None.

#### `details()`
- **Signature:** `details()`
- **Returns:** `''` always.
- **Errors:** None.

### `CallContext`
Constructor: `CallContext(invocation_metadata=None, timeout=None)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `invocation_metadata` | list / None | `None` | Stored in `.invocation_metadata` (empty list when falsy). |
| `timeout` | any / None | `None` | Stored in `.timeout`. |

Public methods:

#### `initial_metadata()`
- **Returns:** `[]` always.

#### `trailing_metadata()`
- **Returns:** `[]` always.

#### `code()`
- **Returns:** `StatusCode.OK` always.

#### `details()`
- **Returns:** `''` always.

#### `is_active()`
- **Returns:** `False` always.

#### `cancel()`
- **Returns:** None. No-op.

#### `time_remaining()`
- **Returns:** the stored `timeout` value unchanged (no countdown).

### `Channel`
Constructor: `Channel(target='', credentials=None, options=None, compression=None)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `target` | str | `''` | Server address — stored as `str(target)`. |
| `credentials` | ChannelCredentials / None | `None` | Stored; never used for a handshake. |
| `options` | list / None | `None` | Stored as a list. |
| `compression` | any / None | `None` | Accepted, discarded. |

Connectivity always reports `SHUTDOWN` — there is no real connection.

Public methods:

#### `connectivity_state(try_to_connect=False)`
- **Signature:** `connectivity_state(try_to_connect=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `try_to_connect` | bool | `False` | Ignored. |

- **Returns:** `ChannelConnectivity.SHUTDOWN` always.
- **Errors:** None.

#### `subscribe(callback, try_to_connect=False)`
- **Signature:** `subscribe(callback, try_to_connect=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `callback` | callable | — | Ignored. |
  | `try_to_connect` | bool | `False` | Ignored. |

- **Returns:** None. No-op.

#### `unsubscribe(callback)`
- **Signature:** `unsubscribe(callback)`
- **Returns:** None. No-op.

#### `close()`
- **Signature:** `close()`
- **Returns:** None. No-op (channel holds no resources).

#### `__enter__()`
- **Returns:** `self`.

#### `__exit__(*_)`
- Calls `close()`; returns `None`.

#### `unary_unary(method, request_serializer=None, response_deserializer=None)`
- **Signature:** `unary_unary(method, request_serializer=None, response_deserializer=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `method` | str | — | Fully-qualified method name, e.g. `/pkg.Service/Method`. |
  | `request_serializer` | callable / None | `None` | Request → bytes serializer (called in the live call path). |
  | `response_deserializer` | callable / None | `None` | bytes → response deserializer (called on the response). |

- **Returns:** `_MethodStub` of kind `'unary_unary'`.
- **Errors:** None.

#### `unary_stream(method, request_serializer=None, response_deserializer=None)`
- **Signature:** `unary_stream(method, request_serializer=None, response_deserializer=None)`
- **Returns:** `_MethodStub` of kind `'unary_stream'`.
- **Errors:** Calling the stub raises `RpcError` (see `_MethodStub`).

#### `stream_unary(method, request_serializer=None, response_deserializer=None)`
- **Signature:** `stream_unary(method, request_serializer=None, response_deserializer=None)`
- **Returns:** `_MethodStub` of kind `'stream_unary'`.
- **Errors:** Calling the stub raises `RpcError`.

#### `stream_stream(method, request_serializer=None, response_deserializer=None)`
- **Signature:** `stream_stream(method, request_serializer=None, response_deserializer=None)`
- **Returns:** `_MethodStub` of kind `'stream_stream'`.
- **Errors:** Calling the stub raises `RpcError`.

#### `__repr__()`
- **Returns:** `"Channel('<target>')"`.

### `_MethodStub` (returned by the `Channel` method factories)
Constructor: `_MethodStub(channel, method, kind, request_serializer=None, response_deserializer=None)` — normally obtained via `Channel.unary_unary(...)` etc., not constructed directly.

Public methods:

#### `__call__(request, timeout=None, metadata=None, credentials=None, wait_for_ready=None, compression=None)`
- **Signature:** `__call__(request, timeout=None, metadata=None, credentials=None, wait_for_ready=None, compression=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `request` | any | — | Request message; serialized (if a serializer is set) and must become `bytes`/`bytearray`. |
  | `timeout` | any / None | `None` | Ignored. |
  | `metadata` | list / None | `None` | Ignored. |
  | `credentials` | CallCredentials / None | `None` | Ignored. |
  | `wait_for_ready` | bool / None | `None` | Ignored. |
  | `compression` | Compression / None | `None` | Ignored. |

- **Returns:** for `unary_unary`, the raw response bytes (or the deserializer's result); for all other kinds, never returns normally.
- **Errors:** For `unary_unary`: raises `RpcError` when no Python-to-console bridge exists (always, on this image) or the kernel `grpc call` command fails (status parsed from `remote status=<n>` in the output via `_status_from_int`); raises `TypeError` if the serialized request is not bytes. For other kinds: always raises `RpcError("gRPC call to '<method>' failed: network unavailable on bare-metal NexusAI OS")`.
- FFI bridge: writes the payload to `/tmp/gq`, runs `grpc call <target> <method> /tmp/gq /tmp/gs` through a Python-to-console bridge that does not exist on this image, requires the output to start with `grpc call: ok`, then reads the response from `/tmp/gs` (max 65535 bytes).

#### `with_call(request, **kwargs)`
- **Signature:** `with_call(request, **kwargs)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `request` | any | — | Forwarded to `__call__`. |
  | `**kwargs` | — | — | Forwarded to `__call__`. |

- **Returns:** tuple `(result, CallContext())`.
- **Errors:** Same as `__call__`.

#### `future(request, **kwargs)`
- **Signature:** `future(request, **kwargs)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `request` | any | — | Forwarded to `__call__`. |
  | `**kwargs` | — | — | Forwarded to `__call__`. |

- **Returns:** `Future` already completed with the call result, or completed with the raised exception.
- **Errors:** None at call time; the exception (if any) surfaces via `future.result()`.

### `Server`
Constructor: `Server(thread_pool=None, handlers=None, interceptors=None, options=None, maximum_concurrent_rpcs=None, compression=None)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `thread_pool` | any / None | `None` | Discarded. |
| `handlers` | list / None | `None` | Stored in `._handlers`. |
| `interceptors` | list / None | `None` | Stored in `._interceptors`. |
| `options` | list / None | `None` | Stored in `._options`. |
| `maximum_concurrent_rpcs` | any / None | `None` | Discarded. |
| `compression` | any / None | `None` | Discarded. |

Public methods:

#### `add_generic_rpc_handlers(handlers)`
- **Signature:** `add_generic_rpc_handlers(handlers)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `handlers` | iterable | — | Appended to `._handlers` via `extend`. |

- **Returns:** None.
- **Errors:** None.

#### `add_insecure_port(address)`
- **Signature:** `add_insecure_port(address)`
- **Returns:** Never returns normally.
- **Errors:** **STUB** — always raises `NotImplementedError("gRPC server listen unavailable on bare-metal NexusAI OS")`.

#### `add_secure_port(address, credentials)`
- **Signature:** `add_secure_port(address, credentials)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `address` | str | — | Ignored. |
  | `credentials` | ServerCredentials | — | Ignored. |

- **Returns:** Never returns normally.
- **Errors:** **STUB** — always raises `NotImplementedError("gRPC server listen unavailable on bare-metal NexusAI OS")`.

#### `start()`
- **Signature:** `start()`
- **Returns:** Never returns normally.
- **Errors:** **STUB** — always raises `NotImplementedError("gRPC server unavailable on bare-metal NexusAI OS")`.

#### `stop(grace=None)`
- **Signature:** `stop(grace=None)`
- **Returns:** None. No-op.

#### `wait_for_termination(timeout=None)`
- **Signature:** `wait_for_termination(timeout=None)`
- **Returns:** None. No-op (never blocks).

#### `__enter__()`
- **Returns:** `self`.

#### `__exit__(*_)`
- Calls `stop()`; returns `None`.

### `MethodDescriptor`
Constructor: `MethodDescriptor(name='', full_name='', index=0, containing_service=None, input_type=None, output_type=None, client_streaming=False, server_streaming=False)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `name` | str | `''` | Stored in `.name`. |
| `full_name` | str | `''` | Stored in `.full_name`. |
| `index` | int | `0` | Accepted but **not stored** (differs from CPython). |
| `containing_service` | any / None | `None` | Accepted but **not stored**. |
| `input_type` | any / None | `None` | Stored in `.input_type`. |
| `output_type` | any / None | `None` | Stored in `.output_type`. |
| `client_streaming` | bool | `False` | Stored in `.client_streaming`. |
| `server_streaming` | bool | `False` | Stored in `.server_streaming`. |

No methods.

### `ServiceRpcHandlers`
Constructor: default (no parameters).

#### `service_name()`
- **Returns:** `''` always.

#### `service_methods()`
- **Returns:** `{}` always.
- Base class intended for subclassing; default implementation is empty.

### `HandlerCallDetails`
Constructor: `HandlerCallDetails(method='', invocation_metadata=None)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `method` | str | `''` | Stored in `.method`. |
| `invocation_metadata` | list / None | `None` | Stored in `.invocation_metadata` (empty list when falsy). |

No methods.

### `UnaryUnaryClientInterceptor`
Constructor: default.

#### `intercept_unary_unary(continuation, client_call_details, request)`
- **Signature:** `intercept_unary_unary(continuation, client_call_details, request)`
- **Returns:** `continuation(client_call_details, request)` — pass-through base implementation.
- **Errors:** None.

### `UnaryStreamClientInterceptor`
Constructor: default.

#### `intercept_unary_stream(continuation, client_call_details, request)`
- **Signature:** `intercept_unary_stream(continuation, client_call_details, request)`
- **Returns:** `continuation(client_call_details, request)`.
- **Errors:** None.

### `StreamUnaryClientInterceptor`
Constructor: default.

#### `intercept_stream_unary(continuation, client_call_details, iterator)`
- **Signature:** `intercept_stream_unary(continuation, client_call_details, iterator)`
- **Returns:** `continuation(client_call_details, iterator)`.
- **Errors:** None.

### `StreamStreamClientInterceptor`
Constructor: default.

#### `intercept_stream_stream(continuation, client_call_details, iterator)`
- **Signature:** `intercept_stream_stream(continuation, client_call_details, iterator)`
- **Returns:** `continuation(client_call_details, iterator)`.
- **Errors:** None.

### `ClientCallDetails`
Constructor: `ClientCallDetails(method='', timeout=None, metadata=None, credentials=None)`

| Name | Type | Default | Description |
|------|------|---------|-------------|
| `method` | str | `''` | Stored in `.method`. |
| `timeout` | any / None | `None` | Stored in `.timeout`. |
| `metadata` | list / None | `None` | Stored in `.metadata` (empty list when falsy). |
| `credentials` | any / None | `None` | Stored in `.credentials`. |

No methods.

### `ServerInterceptor`
Constructor: default.

#### `intercept_service(continuation, handler_call_details)`
- **Signature:** `intercept_service(continuation, handler_call_details)`
- **Returns:** `continuation(handler_call_details)` — pass-through base implementation.
- **Errors:** None.

## Example

The one live code path is a unary-unary call bridged through the kernel `grpc call`
console command (requires the `_os` native module with a `shell` function):

```python
import grpc

channel = grpc.insecure_channel('10.0.2.2:50051')
stub = channel.unary_unary(
    '/helloworld.Greeter/SayHello',
    request_serializer=lambda req: req.SerializeToString(),
    response_deserializer=lambda data: data,   # raw bytes; parse as needed
)
try:
    reply = stub(b'\x00')          # writes /tmp/gq, runs `grpc call ...`,
    print(reply)                   # reads /tmp/gs
except grpc.RpcError as e:
    print('call failed:', e.code(), e.details())

# Offline API-surface usage: futures and status codes work without a network.
fut = grpc.channel_ready_future(channel)   # already failed with RpcError
print(fut.done())                          # True
```

Server-side calls and all streaming RPC kinds are stubbed and raise
`NotImplementedError`/`RpcError` as described above.
