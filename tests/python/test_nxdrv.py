"""Host tests for the NXDRV package and signing tool."""

from __future__ import annotations

import hashlib
import pathlib
import struct
import sys
import tempfile


ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))

import nxdrv
import sign_sandbox_manifest


def main() -> None:
    descriptor = nxdrv.trailer("tmp102", 40, "i2c1", 0x48)
    assert len(descriptor) == 64
    assert descriptor[:8] == b"NXDRV001"
    assert descriptor[8:14] == b"tmp102"
    assert struct.unpack_from("<I", descriptor, 32)[0] == 40
    assert descriptor[36] == 1
    assert descriptor[37] == 4
    assert struct.unpack_from("<H", descriptor, 38)[0] == 0x48
    assert descriptor[44:48] == b"i2c1"
    assert descriptor[52:] == bytes(12)
    native = nxdrv.trailer("native-irq", 45, "gic", 27, native_el1=True, resident=True, irq=True)
    assert native[36] == 2
    assert struct.unpack_from("<I", native, 52)[0] == 0b111
    try:
        nxdrv.trailer("tmp102", 40, "i2c1", 0x80)
    except ValueError:
        pass
    else:
        raise AssertionError("invalid I2C address accepted")
    try:
        nxdrv.trailer("native-irq", 45, "gic", 27, native_el1=True)
    except ValueError:
        pass
    else:
        raise AssertionError("native module without a lifecycle was accepted")
    for arguments in (
        ("native", 45, "i2c1", 0x48, {"native_el1": True, "resident": True}),
        ("probe", 40, "i2c1", 0x48, {"resident": True}),
        ("native", 45, "gic", 1020, {"native_el1": True, "irq": True}),
    ):
        try:
            nxdrv.trailer(*arguments[:4], **arguments[4])
        except ValueError:
            pass
        else:
            raise AssertionError(f"invalid execution scope accepted: {arguments}")

    with tempfile.TemporaryDirectory(prefix="nxdrv-test-") as temporary:
        root = pathlib.Path(temporary)
        private = root / "driver.key"
        public = root / "driver.pub"
        assert sign_sandbox_manifest.main([
            "keygen", "--priv-out", str(private), "--pub-out", str(public)
        ]) == 0
        elf = root / "probe.elf"
        elf.write_bytes(b"\x7fELFfixture")
        package = root / "probe.nxdrv"
        manifest = root / "probe.nsmf"
        assert nxdrv.main([
            "pack", "--elf", str(elf), "--name", "probe", "--script-id", "40",
            "--bus", "virtual0", "--address", "0x48", "--out", str(package),
        ]) == 0
        assert nxdrv.main([
            "sign", "--priv", str(private), "--package", str(package),
            "--script-id", "40", "--version", "1", "--out", str(manifest),
        ]) == 0
        assert nxdrv.main([
            "verify", "--pub", str(public), "--package", str(package),
            "--manifest", str(manifest),
        ]) == 0
        blob = manifest.read_bytes()
        assert blob[20:52] == hashlib.sha256(package.read_bytes()).digest()
        package.write_bytes(package.read_bytes() + b"tampered")
        assert nxdrv.main([
            "verify", "--pub", str(public), "--package", str(package),
            "--manifest", str(manifest),
        ]) == 1

    print("PASS: test_nxdrv")


if __name__ == "__main__":
    main()
