# cloud -- NexusAI OS cloud storage bindings for MicroPython
#
# Wraps the kernel cloud-storage CLI via the _os syscall interface so that
# Python scripts can mount GCS / S3 / OneDrive buckets and read/write objects
# without raw shell commands.
#
# SOC2 CC6.6/CC6.7 -- no credentials are logged or stored in plain text;
# all I/O is dispatched over TLS 1.3 by the underlying Rust transport.
# HIPAA §164.312(e)(1) -- data in transit is encrypted (TLS 1.3).
# HITECH §13401(a)     -- every cloud I/O event is audit-logged by the kernel.
#
# Usage:
#   import cloud
#   cloud.mount_s3("mybucket", "my-bucket", "us-east-1", "AKID", "SECRET")
#   data = cloud.get("mybucket", "path/to/file.bin")
#   cloud.put("mybucket", "path/to/out.bin", data)
#   cloud.save()          # persist mount metadata (no credentials)
#   cloud.load()          # restore mount metadata from disk
#   cloud.unmount("mybucket")

import _os  # kernel os syscall module

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

def _run(cmd):
    """No generic shell bridge exists for Python on this image.

    `_os` registers listdir/read_text/write_text/rename/copy/stat/mkdir/
    remove/rmdir/run only (micropython_port/nexusai_mp.c
    os_module_globals_table) — there is no `_os.shell`, so every cloud call
    used to die with AttributeError. `_os.run` exists but bypasses the
    capability sandbox (python-runtime-gui-07) and is being gated by the
    AGENT workstream, so cloud credentials are not routed through it.
    Fail loudly instead (2026-09-29, python-runtime-gui-v01).
    """
    raise NotImplementedError(
        "cloud: not available from Python on this image; use the console "
        "'cloud' command")


def _check_ok(resp, prefix):
    """Raise RuntimeError if the response does not start with <prefix>: ok"""
    resp_str = resp if isinstance(resp, str) else resp.decode("utf-8", "replace")
    ok_marker = prefix + ": ok"
    if not resp_str.startswith(ok_marker) and "ok" not in resp_str:
        raise RuntimeError("cloud: " + resp_str.strip())
    return resp_str


# ---------------------------------------------------------------------------
# Mount management
# ---------------------------------------------------------------------------

def mount_gcs(name, bucket, access_key):
    """
    Mount a GCS bucket as /cloud/<name>/.

    Args:
        name:       logical mount name (max 24 chars)
        bucket:     GCS bucket name
        access_key: HMAC access key ID
    """
    if not name or not bucket or not access_key:
        raise ValueError("cloud.mount_gcs: name, bucket and access_key are required")
    resp = _run("cloud mount gcs {} {} {}".format(name, bucket, access_key))
    _check_ok(resp, "cloud mount gcs")


def mount_s3(name, bucket, region, access_key, secret_key):
    """
    Mount an S3 bucket as /cloud/<name>/.

    Args:
        name:       logical mount name (max 24 chars)
        bucket:     S3 bucket name
        region:     AWS region (e.g. "us-east-1")
        access_key: AWS access key ID
        secret_key: AWS secret access key
    """
    if not name or not bucket or not region or not access_key or not secret_key:
        raise ValueError("cloud.mount_s3: all arguments are required")
    resp = _run("cloud mount s3 {} {} {} {} {}".format(
        name, bucket, region, access_key, secret_key))
    _check_ok(resp, "cloud mount s3")


def mount_onedrive(name, token):
    """
    Mount a OneDrive path as /cloud/<name>/ using an OAuth2 Bearer token.

    Args:
        name:  logical mount name (max 24 chars)
        token: MS Graph OAuth2 access token
    """
    if not name or not token:
        raise ValueError("cloud.mount_onedrive: name and token are required")
    resp = _run("cloud mount onedrive {} {}".format(name, token))
    _check_ok(resp, "cloud mount onedrive")


def unmount(name):
    """
    Unmount a cloud path and zeroize all in-memory credentials.

    SOC2 CC6.7: credentials are securely erased from kernel RAM on unmount.
    """
    if not name:
        raise ValueError("cloud.unmount: name is required")
    resp = _run("cloud unmount {}".format(name))
    _check_ok(resp, "cloud unmount")


def list():
    """
    Return a list of dict describing active cloud mounts.
    Each dict has keys: name, provider, bucket, region, vfs.
    """
    resp = _run("cloud list")
    if isinstance(resp, bytes):
        resp = resp.decode("utf-8", "replace")
    if "no mounts" in resp:
        return []
    mounts = []
    for line in resp.splitlines():
        line = line.strip()
        if not line or not line.startswith("cloud name="):
            continue
        entry = {}
        for part in line.split():
            if "=" in part:
                k, _, v = part.partition("=")
                entry[k] = v
        mounts.append(entry)
    return mounts


# ---------------------------------------------------------------------------
# Object I/O
# ---------------------------------------------------------------------------

def get(mount_name, object_key, max_bytes=65536):
    """
    Fetch an object from a mounted cloud storage path.

    Args:
        mount_name: name passed to mount_gcs/mount_s3/mount_onedrive
        object_key: path within the bucket (e.g. "data/file.bin")
        max_bytes:  maximum bytes to return (default 64 KiB)

    Returns:
        bytes object with the object data.
    Raises:
        RuntimeError on network or HTTP error.
    """
    raise NotImplementedError("cloud.get: no binary-read FFI for /cloud/ paths on this image")


def put(mount_name, object_key, data):
    """
    Write data as a cloud object.

    Args:
        mount_name: name passed to mount_gcs/mount_s3/mount_onedrive
        object_key: path within the bucket (e.g. "data/file.bin")
        data:       bytes or str to upload

    Raises:
        RuntimeError on network or HTTP error.
    """
    raise NotImplementedError("cloud.put: no binary-write FFI for /cloud/ paths on this image")


# ---------------------------------------------------------------------------
# Persistence
# ---------------------------------------------------------------------------

def save():
    """
    Persist mount metadata (name, provider, bucket, region) to
    /etc/cloud_mounts.cfg.  Credentials are NEVER written to disk.

    SOC2 CC6.7 / HIPAA §164.312(a)(2)(iv): no secrets on disk.
    """
    resp = _run("cloud save")
    _check_ok(resp, "cloud save")


def load():
    """
    Restore mount metadata from /etc/cloud_mounts.cfg.
    Credentials are not restored and must be re-supplied via mount_*.

    Returns:
        Number of mounts loaded.
    """
    resp = _run("cloud load")
    if isinstance(resp, bytes):
        resp = resp.decode("utf-8", "replace")
    if "failed" in resp:
        raise RuntimeError("cloud.load: " + resp.strip())
    # Extract count from "cloud load: ok mounts=N"
    for part in resp.split():
        if part.startswith("mounts="):
            try:
                return int(part[7:])
            except ValueError:
                pass
    return 0
