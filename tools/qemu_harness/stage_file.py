"""Stage a binary file onto the device over the serial console (2026-11-04).

`writehex` the first chunk, `appendhex` the rest.  64 data bytes per line is
the console verb's own payload cap (cli.rs: `let mut bin = [0u8; 64]`).
Slow (a 66 KiB Wasm app is ~1,000 commands, about a minute under QEMU) but
needs no network, disk image tooling or SFTP.
"""

CHUNK = 64


def stage(con, path: str, data: bytes, timeout: float = 30.0) -> None:
    assert len(path) <= 60, "path too long for the console line budget"
    if not data:
        con.run(f"touch {path}", timeout=timeout)
        return
    for off in range(0, len(data), CHUNK):
        verb = "writehex" if off == 0 else "appendhex"
        out = con.run(f"{verb} {path} {data[off:off + CHUNK].hex()}", timeout=timeout)
        # Every writehex/appendhex failure line starts with "writehex:".
        if "writehex:" in out or "appendhex:" in out:
            raise AssertionError(f"staging {path} failed at offset {off}: {out.strip()[-300:]}")
