#!/usr/bin/env python3
"""Export, upload, and install a single-file PyPI module on DigiCyst."""

from __future__ import annotations

import argparse
import binascii
import pathlib
import subprocess
import sys


TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import pypi_singlefile_export


def edge_dir(path: str) -> str:
    parts = path.rsplit("/", 1)
    if len(parts) == 1:
        return "/"
    return parts[0] if parts[0] else "/"


def build_upload_install_commands(
    edge_path: str,
    data: bytes,
    chunk_bytes: int,
    module_name: str,
    install: bool,
    cleanup_source: bool,
) -> list[str]:
    if chunk_bytes <= 0:
        raise ValueError("chunk_bytes must be > 0")

    commands: list[str] = []
    directory = edge_dir(edge_path)
    if directory != "/":
        commands.append(f"mkdir {directory}")
    commands.append(f"rm {edge_path}")

    first = True
    for index in range(0, len(data), chunk_bytes):
        chunk = data[index : index + chunk_bytes]
        payload = binascii.hexlify(chunk).decode("ascii")
        if first:
            commands.append(f"writehex {edge_path} {payload}")
            first = False
        else:
            commands.append(f"appendhex {edge_path} {payload}")

    if install:
        commands.append(f"pip install {edge_path}")
        commands.append(f"pip show {module_name}")
    if cleanup_source:
        commands.append(f"rm {edge_path}")
    commands.append("exit")
    return commands


def upload_commands(host: str, port: int, commands: list[str]) -> None:
    payload = "\n".join(commands) + "\n"
    subprocess.run(
        [sys.executable, "tools/ssh_client.py", host, str(port)],
        input=payload.encode("utf-8"),
        check=True,
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package", help="PyPI package name to export and upload")
    parser.add_argument("--version", help="Specific PyPI version to export")
    parser.add_argument("--module-name", help="Expected module name inside the archive")
    parser.add_argument("--output-dir", default=".state/pypi-export", help="Host export directory")
    parser.add_argument("--edge-path", help="Destination file path on DigiCyst; defaults to /<module>.py")
    parser.add_argument("--ssh-host", default="127.0.0.1")
    parser.add_argument("--ssh-port", type=int, default=2222)
    parser.add_argument("--chunk-bytes", type=int, default=24)
    parser.add_argument("--upload-only", action="store_true", help="Upload the exported file without running pip install")
    parser.add_argument("--cleanup-source", action="store_true", help="Remove the uploaded source file after install/upload")
    parser.add_argument("--print-only", action="store_true", help="Print the DigiCyst commands instead of executing them")
    return parser


def main() -> int:
    parser = build_parser()
    args = parser.parse_args()

    destination = pypi_singlefile_export.export_single_file_package(
        package_name=args.package,
        output_dir=pathlib.Path(args.output_dir),
        version=args.version,
        module_name=args.module_name,
    )
    module_name = destination.stem
    edge_path = args.edge_path or f"/{module_name}.py"
    commands = build_upload_install_commands(
        edge_path=edge_path,
        data=destination.read_bytes(),
        chunk_bytes=args.chunk_bytes,
        module_name=module_name,
        install=not args.upload_only,
        cleanup_source=args.cleanup_source,
    )

    if args.print_only:
        print(f"host export: {destination}")
        print("device commands:")
        for command in commands:
            print(command)
        return 0

    upload_commands(args.ssh_host, args.ssh_port, commands)
    print(f"uploaded {destination.name} to {edge_path}")
    if not args.upload_only:
        print(f"installed DigiCyst module: {module_name}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
