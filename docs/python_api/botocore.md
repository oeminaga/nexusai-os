# `botocore` — offline botocore/boto3 API-surface stub for AWS-style client code

- **Source:** `micropython_port/botocore.py`
- **Import:** `import botocore`
- **Native FFI:** none — pure Python (no kernel service bridge; all network operations are stubbed)
- **Category:** Networking

## Overview

A lightweight MicroPython shim matching the botocore / boto3 API surface:
`Session`, per-service client stubs (S3, EC2, Lambda, DynamoDB, SNS, SQS, IAM,
STS, Bedrock Runtime), `Credentials`, `Config`, and the botocore exception
hierarchy. **Every network operation raises** — `BaseClient._make_api_call()`
raises `EndpointConnectionError` with a "network unavailable on bare-metal
NexusAI OS" message, and waiters, paginators, presigned-URL generation, and
`Session.resource()` raise `NotImplementedError`. The module exists so device
code can build request payloads, parse response dicts, and unit-test AWS-style
logic offline without connectivity. Constraints noted in the file: no
`@property`, no `set()`, no `collections`, no networking (MicroPython
bare-metal). Behavioral divergence from CPython botocore is intentional:
clients are plain stubs, there is no signing, no endpoint resolution, and no
I/O of any kind.

## Constants and module variables

| Name | Value / Type | Meaning |
|---|---|---|
| `_bstr`, `_blist`, `_blen`, `_bdict`, `_bisinstance` | builtins (`str`, `list`, `len`, `dict`, `isinstance`) | Private aliases so the shim survives MicroPython name shadowing. Not public API. |
| `_SERVICE_MAP` | `dict` | Private mapping of service name (`'s3'`, `'ec2'`, `'lambda'`, `'dynamodb'`, `'sns'`, `'sqs'`, `'iam'`, `'sts'`, `'bedrock-runtime'`) to client class; used by `Session.client()`. |
| `_default_session` | `Session` | Private default session used by the module-level `client()` helper. |

No public module-level constants.

## Functions

### `client(service_name, **kwargs)`
- **Signature:** `client(service_name, **kwargs)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `service_name` | `str` | — | AWS service name (e.g. `'s3'`); looked up in `_SERVICE_MAP`. |
  | `**kwargs` | — | — | Forwarded to `Session.client()` (`region_name`, `endpoint_url`, `config`, …). |

- **Returns:** a `BaseClient` subclass instance for the named service (falls back to plain `BaseClient` for unknown names).
- **Errors:** none at construction; any operation on the returned client raises `EndpointConnectionError`.
- Note: mirrors `boto3.client()` via a module-private default session.

### `session()`
- **Signature:** `session()`
- **Parameters:** none.
- **Returns:** a new `Session` instance (region defaults to `'us-east-1'`).
- **Errors:** none.

### `serialize_param(value)`
- **Signature:** `serialize_param(value)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `value` | any | — | Python value converted to an AWS-style DynamoDB attribute map. |

- **Returns:** `dict` — DynamoDB typed attribute map: `None`→`{'NULL': True}`, `str`→`{'S': ...}`, `bool`→`{'BOOL': ...}`, `int`/`float`→`{'N': str(...)}`, `list`/`tuple`→`{'L': [...]}` (recursive), `dict`→`{'M': {...}}` (recursive); any other type is stringified via `str()` into `{'S': ...}`.
- **Errors:** none. Pure function, no I/O.
- Note: only the `S`/`N`/`BOOL`/`L`/`M`/`NULL` types are produced; `B`, `SS`, `NS`, `BS` are not handled.

### `deserialize_param(attr)`
- **Signature:** `deserialize_param(attr)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `attr` | `dict` | — | DynamoDB typed attribute map to reverse. |

- **Returns:** the original Python value. `{'N': v}` tries `int(v)` and falls back to `float(v)`; `'L'`/`'M'` recurse; `'NULL'`→`None`; an unrecognized map returns `None`.
- **Errors:** none. Pure function, no I/O.
- Note: reverse of `serialize_param`; does not handle `B`, `SS`, `NS`, `BS` (returns `None` for them).

## Classes

### `BotocoreError(Exception)`
Base exception for all botocore errors in this shim. Plain subclass, no extra
members. Exposed (with all other exceptions below) via the `exceptions`
namespace class.

### `ClientError(BotocoreError)`
- **Signature:** `ClientError(error_response, operation_name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `error_response` | `dict` | — | AWS error-response dict with an `'Error'` key containing `'Code'` and `'Message'`. |
  | `operation_name` | `str` | — | Name of the API operation that failed. |

- **Constructor behavior:** stores `.response` (a copy of the dict) and
  `.operation_name`; message is
  `"An error occurred (<Code>) when calling the <operation_name> operation: <Message>"`
  (`'Unknown'` / `''` defaults when the keys are absent).
- **Errors:** none (it *is* the error type).

### `NoCredentialsError(BotocoreError)`
Raised when credentials are required but absent. Pass-through subclass.

### `PartialCredentialsError(BotocoreError)`
Raised when only part of the credential set is present. Pass-through subclass.

### `EndpointConnectionError(BotocoreError)`
Raised by `BaseClient._make_api_call()` for **every** API call — this is the
stub's universal "network unavailable on bare-metal NexusAI OS" signal.

### `ReadTimeoutError(BotocoreError)`
Pass-through subclass (never actually raised — no I/O exists).

### `ConnectTimeoutError(BotocoreError)`
Pass-through subclass (never actually raised).

### `WaiterError(BotocoreError)`
Pass-through subclass (waiters raise `NotImplementedError` instead).

### `ParamValidationError(BotocoreError)`
Pass-through subclass (no parameter validation is implemented).

### `DataNotFoundError(BotocoreError)`
Pass-through subclass (never actually raised).

### `exceptions`
A plain class (not an instance) used as a namespace: each attribute is one of
the exception classes above (`exceptions.BotocoreError`,
`exceptions.ClientError`, …). Mirrors `botocore.exceptions`.

### `Credentials`
- **Signature:** `Credentials(access_key='', secret_key='', token=None, method='explicit')`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `access_key` | `str` | `''` | AWS access key id. |
  | `secret_key` | `str` | `''` | AWS secret access key. |
  | `token` | `str` / `None` | `None` | Session/security token. |
  | `method` | `str` | `'explicit'` | Credential source label (e.g. `'explicit'`). |

- Attributes: `.access_key`, `.secret_key`, `.token`, `.method`.

#### `get_frozen_credentials()`
- **Signature:** `get_frozen_credentials()`
- **Returns:** `self` — this class is already immutable for stub purposes.
- **Errors:** none.

#### `__repr__()`
- **Returns:** `"Credentials(access_key=\"<first-4-chars>****\", method=\"<method>\")"` — the secret key is never printed and the access key is masked to its first 4 characters.

### `Config`
- **Signature:** `Config(region_name=None, signature_version=None, user_agent=None, connect_timeout=60, read_timeout=60, max_pool_connections=10, retries=None, s3=None, proxies=None, parameter_validation=True, inject_host_prefix=True, use_dualstack_endpoint=False, use_fips_endpoint=False, **kwargs)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `region_name` | `str` / `None` | `None` | AWS region. |
  | `signature_version` | `str` / `None` | `None` | Request signing version (recorded only; no signing occurs). |
  | `user_agent` | `str` / `None` | `None` | Accepted but not stored. |
  | `connect_timeout` | `int` | `60` | Connect timeout, seconds (recorded only). |
  | `read_timeout` | `int` | `60` | Read timeout, seconds (recorded only). |
  | `max_pool_connections` | `int` | `10` | Accepted but not stored. |
  | `retries` | `dict` / `None` | `None` | Stored as `retries or {'max_attempts': 3}`. |
  | `s3` | `dict` / `None` | `None` | Stored as `s3 or {}`. |
  | `proxies` | — | `None` | Accepted but not stored. |
  | `parameter_validation` | `bool` | `True` | Stored as `.parameter_validation`. |
  | `inject_host_prefix`, `use_dualstack_endpoint`, `use_fips_endpoint` | `bool` | `True` / `False` / `False` | Accepted but not stored. |
  | `**kwargs` | — | — | Extra options captured into `._extra` (a `dict`). |

- Note: `user_agent`, `max_pool_connections`, `proxies`, and the three
  endpoint flags are accepted for API compatibility and silently dropped —
  they appear in the signature but are not assigned to attributes.

#### `merge(other)`
- **Signature:** `merge(other)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `other` | `Config` | — | Config whose fields take precedence. |

- **Returns:** a new `Config` combining `other.region_name` / `other.signature_version` (falling back to `self`'s) and `other`'s timeouts. Partial implementation: `retries`, `s3`, `parameter_validation`, and `._extra` are **not** merged.

### `BaseClient`
Base class for all AWS service client stubs. Class attribute
`_service_model = 'unknown'`.

- **Signature:** `BaseClient(service_name, region_name='us-east-1', api_version=None, use_ssl=True, verify=None, endpoint_url=None, aws_access_key_id=None, aws_secret_access_key=None, aws_session_token=None, config=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `service_name` | `str` | — | AWS service name; coerced to `str`. |
  | `region_name` | `str` | `'us-east-1'` | Region recorded in `.meta`. |
  | `api_version` | — | `None` | Accepted, unused. |
  | `use_ssl` | `bool` | `True` | Accepted, unused. |
  | `verify` | — | `None` | Accepted, unused. |
  | `endpoint_url` | `str` / `None` | `None` | Overrides the synthesized `https://<service>.<region>.amazonaws.com` endpoint. |
  | `aws_access_key_id`, `aws_secret_access_key`, `aws_session_token` | `str` / `None` | `None` | Stored in `._credentials` (session token is not forwarded to `Credentials`). |
  | `config` | `Config` / `None` | `None` | Stored as `._config`; defaults to `Config(region_name=region_name)`. |

- Attributes: `._service_name`, `.meta` (a `_ClientMeta`), `._credentials`,
  `._config`, `._endpoint`.

#### `_make_api_call(operation_name, api_params)` (private, but the sink for every operation)
- Always raises `EndpointConnectionError("Cannot connect to '<endpoint>' endpoint: network unavailable on bare-metal NexusAI OS.")`. Every public operation method below funnels into it, so every API call on every client stub raises this error.

#### `get_waiter(waiter_name)`
- **Signature:** `get_waiter(waiter_name)`
- **Returns:** a `_Waiter` instance named `waiter_name`.
- **Errors:** none at construction; `_Waiter.wait()` raises `NotImplementedError`. **STUB.**

#### `get_paginator(operation_name)`
- **Signature:** `get_paginator(operation_name)`
- **Returns:** a `_Paginator` instance for `operation_name`.
- **Errors:** none at construction; `_Paginator.paginate()` raises `NotImplementedError`. **STUB.**

#### `can_paginate(operation_name)`
- **Signature:** `can_paginate(operation_name)`
- **Returns:** `False` always.
- **Errors:** none.

#### `__repr__()`
- **Returns:** `"<ClassName>(region='<region>')"`.

### `S3Client(BaseClient)`
Service name `'s3'`. Constructor `S3Client(**kw)` forwards all keyword args to `BaseClient.__init__`.

| Method | Signature | Returns / Errors |
|---|---|---|
| `list_buckets` | `list_buckets(**k)` | Raises `EndpointConnectionError` via `_make_api_call('ListBuckets', k)`. **STUB.** |
| `get_object` | `get_object(**k)` | Raises `EndpointConnectionError` (`GetObject`). **STUB.** |
| `put_object` | `put_object(**k)` | Raises `EndpointConnectionError` (`PutObject`). **STUB.** |
| `delete_object` | `delete_object(**k)` | Raises `EndpointConnectionError` (`DeleteObject`). **STUB.** |
| `list_objects_v2` | `list_objects_v2(**k)` | Raises `EndpointConnectionError` (`ListObjectsV2`). **STUB.** |
| `copy_object` | `copy_object(**k)` | Raises `EndpointConnectionError` (`CopyObject`). **STUB.** |
| `create_bucket` | `create_bucket(**k)` | Raises `EndpointConnectionError` (`CreateBucket`). **STUB.** |
| `delete_bucket` | `delete_bucket(**k)` | Raises `EndpointConnectionError` (`DeleteBucket`). **STUB.** |
| `generate_presigned_url` | `generate_presigned_url(op, Params=None, ExpiresIn=3600, **k)` | Raises `NotImplementedError("Presigned URL generation requires AWS credentials on bare-metal NexusAI OS")`. **STUB.** `op` is the S3 operation name, `Params` a params dict, `ExpiresIn` seconds (default 3600). |

### `EC2Client(BaseClient)`
Service name `'ec2'`. Constructor `EC2Client(**kw)`.

| Method | Signature | Returns / Errors |
|---|---|---|
| `describe_instances` | `describe_instances(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `run_instances` | `run_instances(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `terminate_instances` | `terminate_instances(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `describe_vpcs` | `describe_vpcs(**k)` | Raises `EndpointConnectionError`. **STUB.** |

### `LambdaClient(BaseClient)`
Service name `'lambda'`. Constructor `LambdaClient(**kw)`.

| Method | Signature | Returns / Errors |
|---|---|---|
| `invoke` | `invoke(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `list_functions` | `list_functions(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `create_function` | `create_function(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `delete_function` | `delete_function(**k)` | Raises `EndpointConnectionError`. **STUB.** |

### `DynamoDBClient(BaseClient)`
Service name `'dynamodb'`. Constructor `DynamoDBClient(**kw)`.

| Method | Signature | Returns / Errors |
|---|---|---|
| `get_item` | `get_item(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `put_item` | `put_item(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `delete_item` | `delete_item(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `query` | `query(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `scan` | `scan(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `list_tables` | `list_tables(**k)` | Raises `EndpointConnectionError`. **STUB.** |

### `SNSClient(BaseClient)`
Service name `'sns'`. Constructor `SNSClient(**kw)`.

| Method | Signature | Returns / Errors |
|---|---|---|
| `publish` | `publish(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `list_topics` | `list_topics(**k)` | Raises `EndpointConnectionError`. **STUB.** |

### `SQSClient(BaseClient)`
Service name `'sqs'`. Constructor `SQSClient(**kw)`.

| Method | Signature | Returns / Errors |
|---|---|---|
| `send_message` | `send_message(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `receive_message` | `receive_message(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `delete_message` | `delete_message(**k)` | Raises `EndpointConnectionError`. **STUB.** |

### `IAMClient(BaseClient)`
Service name `'iam'`. Constructor `IAMClient(**kw)`.

| Method | Signature | Returns / Errors |
|---|---|---|
| `list_users` | `list_users(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `list_roles` | `list_roles(**k)` | Raises `EndpointConnectionError`. **STUB.** |

### `STSClient(BaseClient)`
Service name `'sts'`. Constructor `STSClient(**kw)`.

| Method | Signature | Returns / Errors |
|---|---|---|
| `get_caller_identity` | `get_caller_identity(**k)` | Raises `EndpointConnectionError`. **STUB.** |
| `assume_role` | `assume_role(**k)` | Raises `EndpointConnectionError`. **STUB.** |

### `BedrockRuntimeClient(BaseClient)`
Service name `'bedrock-runtime'`. Constructor `BedrockRuntimeClient(**kw)`.

| Method | Signature | Returns / Errors |
|---|---|---|
| `invoke_model` | `invoke_model(**k)` | Raises `EndpointConnectionError`. **STUB.** |

### `_ClientMeta` (private helper)
Holds `region_name` (default `'us-east-1'`) and `endpoint_url`; attached to
clients as `.meta`. Documented because `.meta` is the public access path.

### `_Waiter` (private helper)
- **Signature:** `_Waiter(name)`
- Method `wait(**kwargs)`: raises `NotImplementedError("Waiter '<name>' requires network on bare-metal NexusAI OS")`. **STUB.**

### `_Paginator` (private helper)
- **Signature:** `_Paginator(operation)`
- Method `paginate(**kwargs)`: raises `NotImplementedError("Paginator '<op>' requires network on bare-metal NexusAI OS")`. **STUB.**

### `Session`
- **Signature:** `Session(aws_access_key_id=None, aws_secret_access_key=None, aws_session_token=None, region_name=None, profile_name=None, botocore_session=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `aws_access_key_id` | `str` / `None` | `None` | Stored as `._access_key` (`''` when falsy). |
  | `aws_secret_access_key` | `str` / `None` | `None` | Stored as `._secret_key` (`''` when falsy). |
  | `aws_session_token` | `str` / `None` | `None` | Stored as `._token`. |
  | `region_name` | `str` / `None` | `None` | Stored as `.region_name`, defaulting to `'us-east-1'`. |
  | `profile_name` | `str` / `None` | `None` | Stored only; no profile loading exists. |
  | `botocore_session` | — | `None` | Accepted, unused (boto3 compatibility). |

#### `client(service_name, region_name=None, api_version=None, use_ssl=True, verify=None, endpoint_url=None, aws_access_key_id=None, aws_secret_access_key=None, aws_session_token=None, config=None)`
- **Returns:** a client instance. The service name is looked up in `_SERVICE_MAP`; unknown names fall back to a plain `BaseClient`. Note: the per-call credential arguments (`aws_access_key_id`, `aws_secret_access_key`, `aws_session_token`), `api_version`, `use_ssl`, and `verify` are accepted but **not forwarded** to the client constructor — only `region_name`, `endpoint_url`, and `config` are.
- **Errors:** none at construction; client operations raise `EndpointConnectionError`.

#### `resource(service_name, **kwargs)`
- Raises `NotImplementedError("boto3 resources unavailable on bare-metal NexusAI OS; use client()")`. **STUB.**

#### `get_credentials()`
- **Returns:** a `Credentials(self._access_key, self._secret_key, self._token)`.
- **Errors:** none. Note: returns a `Credentials` even when both keys are empty (CPython would raise `NoCredentialsError` / `PartialCredentialsError`).

#### `get_available_services()`
- **Returns:** `list` of the nine service names in `_SERVICE_MAP`.
- **Errors:** none.

#### `__repr__()`
- **Returns:** `"Session(region='<region>')"`.

## Example

Based on the module's stated purpose (build request payloads / parse
responses offline, unit-test without AWS connectivity):

```python
import botocore

# Offline DynamoDB attribute-map round trip (pure, no I/O).
item = botocore.serialize_param({'name': 'sensor-1', 'temp': 21.5,
                                 'tags': ['a', 'b'], 'ok': True})
assert botocore.deserialize_param(item) == {'name': 'sensor-1',
                                            'temp': 21.5,
                                            'tags': ['a', 'b'], 'ok': True}

# Session / client stubs: construct clients, but any call raises.
s = botocore.session()
s3 = s.client('s3', region_name='us-east-1')
print(s3.meta.region_name)          # 'us-east-1'
try:
    s3.list_buckets()
except botocore.exceptions.EndpointConnectionError as e:
    print('offline:', e)            # Cannot connect to ... network unavailable
```
