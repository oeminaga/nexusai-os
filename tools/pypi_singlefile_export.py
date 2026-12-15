#!/usr/bin/env python3
"""Export a single-file pure-Python module from a PyPI release for DigiCyst.

This is a host-side helper. DigiCyst can install local `.py` files and direct
HTTPS module URLs, but it does not yet unpack PyPI archives on-device.
"""

from __future__ import annotations

import argparse
import io
import json
import pathlib
import tarfile
import urllib.error
import urllib.request
import zipfile


PYPI_JSON_URL = "https://pypi.org/pypi/{name}/json"
EXCLUDED_SEGMENTS = {
    "__pycache__",
    "docs",
    "doc",
    "tests",
    "test",
    "testing",
    "examples",
    "example",
    "benchmarks",
    "scripts",
    "ci",
    ".github",
    ".gitlab",
    "dist-info",
    "egg-info",
}
EXCLUDED_BASENAMES = {
    "setup.py",
    "conftest.py",
    "noxfile.py",
    "tasks.py",
    "manage.py",
}


class ExportError(RuntimeError):
    pass


def fetch_json(url: str) -> dict:
    try:
        with urllib.request.urlopen(url, timeout=30) as response:
            return json.load(response)
    except urllib.error.HTTPError as exc:
        raise ExportError(f"failed to fetch metadata: HTTP {exc.code}") from exc
    except urllib.error.URLError as exc:
        raise ExportError(f"failed to fetch metadata: {exc.reason}") from exc


def download_bytes(url: str) -> bytes:
    try:
        with urllib.request.urlopen(url, timeout=60) as response:
            return response.read()
    except urllib.error.HTTPError as exc:
        raise ExportError(f"failed to download release artifact: HTTP {exc.code}") from exc
    except urllib.error.URLError as exc:
        raise ExportError(f"failed to download release artifact: {exc.reason}") from exc


def choose_release_file(metadata: dict, version: str | None) -> dict:
    info = metadata.get("info", {})
    resolved_version = version or info.get("version")
    releases = metadata.get("releases", {})
    files = releases.get(resolved_version) or []
    if not files:
        raise ExportError(f"no files found for version {resolved_version!r}")

    preferred = []
    fallback = []
    for item in files:
        packagetype = item.get("packagetype")
        filename = item.get("filename", "")
        if packagetype == "sdist" and filename.endswith((".tar.gz", ".tgz", ".zip")):
            preferred.append(item)
        elif packagetype == "bdist_wheel" and filename.endswith(".whl"):
            fallback.append(item)

    if preferred:
        return preferred[0]
    if fallback:
        return fallback[0]
    raise ExportError("no supported sdist or wheel files found")


def iter_archive_members(filename: str, payload: bytes) -> list[tuple[str, bytes]]:
    if filename.endswith((".tar.gz", ".tgz")):
        with tarfile.open(fileobj=io.BytesIO(payload), mode="r:gz") as archive:
            members = []
            for member in archive.getmembers():
                if not member.isfile():
                    continue
                file_obj = archive.extractfile(member)
                if file_obj is None:
                    continue
                members.append((member.name, file_obj.read()))
            return members

    if filename.endswith((".zip", ".whl")):
        with zipfile.ZipFile(io.BytesIO(payload)) as archive:
            return [
                (member.filename, archive.read(member))
                for member in archive.infolist()
                if not member.is_dir()
            ]

    raise ExportError(f"unsupported archive type: {filename}")


def is_python_candidate(path: str) -> bool:
    candidate = pathlib.PurePosixPath(path)
    if candidate.suffix != ".py":
        return False
    if candidate.name in EXCLUDED_BASENAMES:
        return False
    for segment in candidate.parts:
        if segment.lower() in EXCLUDED_SEGMENTS:
            return False
        if segment.endswith((".dist-info", ".egg-info")):
            return False
    return True


def choose_python_member(members: list[tuple[str, bytes]], module_name: str | None) -> tuple[str, bytes]:
    python_members = [(path, data) for path, data in members if is_python_candidate(path)]
    if not python_members:
        raise ExportError("no usable Python module found in archive")

    if module_name:
        expected = f"{module_name}.py"
        exact = [(path, data) for path, data in python_members if pathlib.PurePosixPath(path).name == expected]
        if len(exact) == 1:
            return exact[0]
        if len(exact) > 1:
            raise ExportError(f"multiple matching modules named {expected} found in archive")

    if len(python_members) == 1:
        return python_members[0]

    preview = ", ".join(path for path, _ in python_members[:6])
    raise ExportError(
        "archive contains multiple Python files; cannot safely export a single-file module: "
        + preview
    )


def export_single_file_package(package_name: str, output_dir: pathlib.Path, version: str | None, module_name: str | None) -> pathlib.Path:
    metadata = fetch_json(PYPI_JSON_URL.format(name=package_name))
    release_file = choose_release_file(metadata, version)
    filename = release_file["filename"]
    artifact = download_bytes(release_file["url"])
    archive_members = iter_archive_members(filename, artifact)

    resolved_module_name = module_name or package_name.replace("-", "_")
    member_path, member_bytes = choose_python_member(archive_members, resolved_module_name)

    output_dir.mkdir(parents=True, exist_ok=True)
    destination = output_dir / f"{resolved_module_name}.py"
    destination.write_bytes(member_bytes)

    print(f"exported {package_name} from {filename}:{member_path} -> {destination}")
    print(f"next: copy {destination.name} to DigiCyst and run `pip install /{destination.name}`")
    return destination


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", help="PyPI package name to inspect")
    parser.add_argument("--version", help="Specific version to export")
    parser.add_argument("--module-name", help="Expected single-file module name inside the archive")
    parser.add_argument(
        "--output-dir",
        default=".state/pypi-export",
        help="Directory where the exported .py file will be written",
    )
    return parser


def main() -> int:
    parser = build_parser()
    args = parser.parse_args()
    try:
        export_single_file_package(
            package_name=args.package,
            output_dir=pathlib.Path(args.output_dir),
            version=args.version,
            module_name=args.module_name,
        )
        return 0
    except ExportError as exc:
        parser.exit(1, f"pypi-singlefile-export: {exc}\n")


if __name__ == "__main__":
    raise SystemExit(main())
