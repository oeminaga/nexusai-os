"""Publisher review certificates and generated driver-catalog regressions."""

from __future__ import annotations

import json
import pathlib
import shutil
import sys
import tempfile

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey


ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools"))

import driver_catalog
import nxdrv
import sign_sandbox_manifest


def key_files(root: pathlib.Path, name: str) -> tuple[pathlib.Path, pathlib.Path]:
    private = Ed25519PrivateKey.generate()
    private_path = root / f"{name}.pem"
    public_path = root / f"{name}.pub.raw"
    private_path.write_bytes(
        private.private_bytes(
            serialization.Encoding.PEM,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        )
    )
    public_path.write_bytes(
        private.public_key().public_bytes(
            serialization.Encoding.Raw, serialization.PublicFormat.Raw
        )
    )
    return private_path, public_path


def expect_refused(arguments: list[str]) -> None:
    assert nxdrv.main(arguments) != 0, arguments


def certificate_tests() -> None:
    with tempfile.TemporaryDirectory(prefix="nxdrv-review-") as temporary:
        root = pathlib.Path(temporary)
        private, public = key_files(root, "publisher")
        _, wrong_public = key_files(root, "wrong")
        package = root / "probe.nxdrv"
        manifest = root / "probe.nsmf"
        certificate = root / "review.json"
        package.write_bytes(b"\x7fELFfixture" + nxdrv.trailer("probe", 40, "i2c1", 0x48))
        blob = sign_sandbox_manifest.build(
            nxdrv.load_pem_private_key(private.read_bytes(), password=None),
            40,
            1,
            sign_sandbox_manifest.caps_bits("hw-bus"),
            package.read_bytes(),
            allow_classical=True,
        )
        manifest.write_bytes(blob)
        assert nxdrv.main([
            "certify", "--priv", str(private), "--pub", str(public),
            "--package", str(package), "--manifest", str(manifest),
            "--reviewer", "Test review board", "--review-date", "2026-12-03",
            "--target", "qemu-virt", "--evidence", "docs/development/loadable-drivers.md",
            "--out", str(certificate),
        ]) == 0
        verify = [
            "verify-cert", "--pub", str(public), "--certificate", str(certificate),
            "--package", str(package), "--manifest", str(manifest),
        ]
        assert nxdrv.main(verify) == 0

        old_output = driver_catalog.OUTPUT
        try:
            driver_catalog.OUTPUT = root / "published"
            reviewed = driver_catalog.process_entry({
                "id": "probe", "title": "Reviewed probe", "summary": "Test entry",
                "status": "publisher-reviewed", "targets": ["qemu-virt"],
                "verification": "certificate_tests", "version": 1,
                "script_id": 40,
                "review": {
                    "package": str(package), "manifest": str(manifest),
                    "certificate": str(certificate), "public_key": str(public),
                },
            }, build=True)
            assert reviewed["review"]["reviewer"] == "Test review board"
            assert reviewed["manifest"] == "drivers/probe.nsmf"
        finally:
            driver_catalog.OUTPUT = old_output

        package.write_bytes(package.read_bytes() + b"tampered")
        expect_refused(verify)
        package.write_bytes(package.read_bytes()[:-8])

        original = certificate.read_bytes()
        document = json.loads(original)
        document["payload"]["reviewer"] = "Changed reviewer"
        certificate.write_text(json.dumps(document))
        expect_refused(verify)

        certificate.write_bytes(original)
        expect_refused([*verify[:2], str(wrong_public), *verify[3:]])
        certificate.write_text('{"payload":{},"payload":{},"signature_algorithm":"Ed25519","signature":""}')
        expect_refused(verify)

        certificate.write_bytes(original)
        manifest.write_bytes(manifest.read_bytes()[:-1] + bytes([manifest.read_bytes()[-1] ^ 1]))
        expect_refused(verify)


def catalog_tests() -> None:
    source = driver_catalog.load_source()
    public = json.loads((driver_catalog.OUTPUT / "catalog.json").read_text())
    for entry in public["drivers"]:
        package = (ROOT / "docs" / "site" / entry["package"]).read_bytes()
        assert nxdrv.descriptor(package)["name"] == entry["id"]
        assert entry["status"] == "sample"
        assert not (driver_catalog.OUTPUT / f"{entry['id']}.nsmf").exists()
        broken = dict(source["drivers"][0])
        broken["script_id"] += 1
        try:
            driver_catalog.process_entry(broken, build=False)
        except ValueError:
            pass
        else:
            raise AssertionError("catalog id/package mismatch accepted")

    with tempfile.TemporaryDirectory(prefix="nxdrv-catalog-") as temporary:
        root = pathlib.Path(temporary)
        old_output, old_page = driver_catalog.OUTPUT, driver_catalog.PAGE
        try:
            driver_catalog.OUTPUT = root / "drivers"
            driver_catalog.PAGE = root / "drivers.html"
            driver_catalog.OUTPUT.mkdir()
            for artifact in old_output.iterdir():
                if artifact.is_file():
                    shutil.copyfile(artifact, driver_catalog.OUTPUT / artifact.name)
            assert driver_catalog.generate(build=True)[0]
            assert driver_catalog.check() == []
            driver_catalog.PAGE.write_text("stale")
            assert driver_catalog.check()
        finally:
            driver_catalog.OUTPUT, driver_catalog.PAGE = old_output, old_page


def main() -> None:
    certificate_tests()
    catalog_tests()
    assert driver_catalog.check() == []
    print("PASS: test_driver_catalog")


if __name__ == "__main__":
    main()
