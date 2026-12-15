# `cloud` — cloud storage (GCS / S3 / OneDrive) object bindings

- **Source:** `micropython_port/cloud.py`
- **Import:** `import cloud`
- **Native FFI:** none usable — every function raises `NotImplementedError` on this image (no Python-to-console bridge and no binary FFI for `/cloud/` paths); the console `cloud` command is the working path.
- **Category:** Networking

## Overview

`cloud` lets Python scripts mount GCS, S3, and OneDrive buckets and read/write objects without raw shell commands. It is a thin pure-Python bridge over the kernel cloud-storage CLI (`cloud mount/list/unmount/save/load`) and the kernel VFS (objects live under `/cloud/<name>/`). All transport is dispatched by the underlying Rust stack over TLS 1.3, and every cloud I/O event is audit-logged by the kernel. Mount functions require non-empty arguments (validated client-side) and raise `RuntimeError` when the kernel response is not an `ok` result; there are no additional feature-gates or capability checks in the module itself.

## Constants and module variables

None.

## Functions

### `mount_gcs(name, bucket, access_key)`

- **Signature:** `mount_gcs(name, bucket, access_key)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `name` | `str` | — | Logical mount name (max 24 chars); becomes `/cloud/<name>/` |
  | `bucket` | `str` | — | GCS bucket name |
  | `access_key` | `str` | — | HMAC access key ID |

- **Returns:** `None` on success.
- **Errors:** `ValueError` if any argument is empty/falsy; `RuntimeError` if the kernel response is not `cloud mount gcs: ok`.
- FFI bridge: shells out to `cloud mount gcs <name> <bucket> <access_key>`.

### `mount_s3(name, bucket, region, access_key, secret_key)`

- **Signature:** `mount_s3(name, bucket, region, access_key, secret_key)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `name` | `str` | — | Logical mount name (max 24 chars); becomes `/cloud/<name>/` |
  | `bucket` | `str` | — | S3 bucket name |
  | `region` | `str` | — | AWS region (e.g. `"us-east-1"`) |
  | `access_key` | `str` | — | AWS access key ID |
  | `secret_key` | `str` | — | AWS secret access key |

- **Returns:** `None` on success.
- **Errors:** `ValueError` if any argument is empty/falsy; `RuntimeError` if the kernel response is not `cloud mount s3: ok`.
- FFI bridge: shells out to `cloud mount s3 <name> <bucket> <region> <access_key> <secret_key>`. The secret is passed on the CLI string; per module header the kernel never logs or stores credentials in plain text (SOC2 CC6.6/CC6.7).

### `mount_onedrive(name, token)`

- **Signature:** `mount_onedrive(name, token)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `name` | `str` | — | Logical mount name (max 24 chars); becomes `/cloud/<name>/` |
  | `token` | `str` | — | MS Graph OAuth2 Bearer access token |

- **Returns:** `None` on success.
- **Errors:** `ValueError` if `name` or `token` is empty/falsy; `RuntimeError` if the kernel response is not `cloud mount onedrive: ok`.
- FFI bridge: shells out to `cloud mount onedrive <name> <token>`.

### `unmount(name)`

- **Signature:** `unmount(name)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `name` | `str` | — | Logical mount name previously passed to a `mount_*` function |

- **Returns:** `None` on success.
- **Errors:** `ValueError` if `name` is empty/falsy; `RuntimeError` if the kernel response is not `cloud unmount: ok`.
- FFI bridge: shells out to `cloud unmount <name>`. Per the docstring, unmount zeroizes all in-memory credentials in kernel RAM (SOC2 CC6.7).

### `list()`

- **Signature:** `list()`
- **Parameters:** None.
- **Returns:** A list of `dict` describing active cloud mounts. Each entry is parsed from a `cloud name=... provider=... bucket=... region=... vfs=...` line, so its keys correspond to whatever `key=value` fields the kernel prints (documented as `name`, `provider`, `bucket`, `region`, `vfs`). Returns `[]` when the kernel reports no mounts.
- **Errors:** Does not raise on the empty case (`"no mounts"` in the response returns `[]`); malformed lines are silently skipped. No `RuntimeError` path — kernel failure text other than "no mounts" would yield an empty or partial list rather than an exception.
- Divergence from CPython's `list` builtin: this module-level function shadows the builtin name after `import cloud` usage, but within the module it is a normal function, not the builtin.

### `get(mount_name, object_key, max_bytes=65536)`

- **Signature:** `get(mount_name, object_key, max_bytes=65536)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `mount_name` | `str` | — | Mount name passed to `mount_gcs` / `mount_s3` / `mount_onedrive` |
  | `object_key` | `str` | — | Path within the bucket (e.g. `"data/file.bin"`) |
  | `max_bytes` | `int` | `65536` | Maximum bytes to return (default 64 KiB) |

- **Returns:** `bytes` object with the object data.
- **Errors:** `RuntimeError` (message prefixed `cloud.get: `) on any underlying error, including network or HTTP errors.
- On device: raises `NotImplementedError`.

### `put(mount_name, object_key, data)`

- **Signature:** `put(mount_name, object_key, data)`
- **Parameters:**

  | Name | Type | Default | Description |
  |------|------|---------|-------------|
  | `mount_name` | `str` | — | Mount name passed to `mount_gcs` / `mount_s3` / `mount_onedrive` |
  | `object_key` | `str` | — | Path within the bucket (e.g. `"data/file.bin"`) |
  | `data` | `bytes` or `str` | — | Data to upload; `str` is encoded to UTF-8 first |

- **Returns:** `None` on success.
- **Errors:** `RuntimeError` (message prefixed `cloud.put: `) on any underlying error, including network or HTTP errors.
- On device: raises `NotImplementedError`.

### `save()`

- **Signature:** `save()`
- **Parameters:** None.
- **Returns:** `None` on success.
- **Errors:** `RuntimeError` if the kernel response is not `cloud save: ok`.
- Persists mount metadata (name, provider, bucket, region) to `/etc/cloud_mounts.cfg`. Credentials are NEVER written to disk (SOC2 CC6.7 / HIPAA §164.312(a)(2)(iv)).

### `load()`

- **Signature:** `load()`
- **Parameters:** None.
- **Returns:** `int` — number of mounts restored, parsed from the kernel's `cloud load: ok mounts=N` response; `0` if no `mounts=N` field is present or its value is not an integer.
- **Errors:** `RuntimeError` if the kernel response contains `"failed"`.
- Restores mount metadata from `/etc/cloud_mounts.cfg`. Credentials are not restored and must be re-supplied via the `mount_*` functions.

## Classes

None.

## Example

```python
import cloud

cloud.mount_s3("mybucket", "my-bucket", "us-east-1", "AKID", "SECRET")
data = cloud.get("mybucket", "path/to/file.bin")
cloud.put("mybucket", "path/to/out.bin", data)
cloud.save()          # persist mount metadata (no credentials)
cloud.load()          # restore mount metadata from disk
cloud.unmount("mybucket")
```
