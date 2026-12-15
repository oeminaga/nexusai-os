#!/usr/bin/env python3
"""Convert, upload, and optionally play a video on NexusAI OS in one flow.

Flow:
1) Convert host video with ffmpeg_prepare_video.py
2) Upload binary to NexusAI OS via SSH CLI commands (writehex/appendhex)
3) Optionally run playback command (video mjpeg|raw ...)
"""

from __future__ import annotations

import argparse
import binascii
import subprocess
from pathlib import Path


def run(cmd: list[str]) -> None:
    subprocess.run(cmd, check=True)


def edge_dir(path: str) -> str:
    p = path.rsplit("/", 1)
    if len(p) == 1:
        return "/"
    return p[0] if p[0] else "/"


def build_upload_commands(edge_path: str, data: bytes, chunk_bytes: int, play_cmd: str | None) -> list[str]:
    if chunk_bytes <= 0:
        raise ValueError("chunk_bytes must be > 0")

    cmds: list[str] = []
    d = edge_dir(edge_path)
    if d != "/":
        cmds.append(f"mkdir {d}")
    cmds.append(f"rm {edge_path}")

    first = True
    for i in range(0, len(data), chunk_bytes):
        chunk = data[i : i + chunk_bytes]
        hx = binascii.hexlify(chunk).decode("ascii")
        if first:
            cmds.append(f"writehex {edge_path} {hx}")
            first = False
        else:
            cmds.append(f"appendhex {edge_path} {hx}")

    if play_cmd:
        cmds.append(play_cmd)
    cmds.append("exit")
    return cmds


def main() -> int:
    p = argparse.ArgumentParser(description="Convert/upload/play video on NexusAI OS")
    p.add_argument("--input", required=True, help="Host input media path")
    p.add_argument("--mode", choices=["mjpeg", "raw"], default="mjpeg")
    p.add_argument("--size", default="320x240", help="Output size WIDTHxHEIGHT")
    p.add_argument("--fps", type=int, default=24)
    p.add_argument("--hwaccel", choices=["none", "videotoolbox"], default="videotoolbox")
    p.add_argument("--host-output", default=".state/upload_video_out.mjpeg", help="Host converted output path")
    p.add_argument("--edge-path", default="/videos/upload_video_out.mjpeg", help="NexusAI OS destination path")
    p.add_argument("--ssh-host", default="127.0.0.1")
    p.add_argument("--ssh-port", type=int, default=2222)
    p.add_argument("--chunk-bytes", type=int, default=24, help="Upload chunk size in bytes")
    p.add_argument("--no-play", action="store_true", help="Upload only, do not run playback")
    p.add_argument("--print-only", action="store_true", help="Print commands without executing")
    args = p.parse_args()

    host_out = Path(args.host_output)
    if host_out.suffix == "":
        host_out = host_out.with_suffix(".mjpeg" if args.mode == "mjpeg" else ".rgb")

    # 1) Convert
    convert_cmd = [
        "python3",
        "tools/ffmpeg_prepare_video.py",
        "--input",
        args.input,
        "--mode",
        args.mode,
        "--size",
        args.size,
        "--fps",
        str(args.fps),
        "--hwaccel",
        args.hwaccel,
        "--output",
        str(host_out),
        "--edge-path",
        args.edge_path,
    ]

    if not args.print_only:
        run(convert_cmd)

    data = host_out.read_bytes() if host_out.exists() else b""
    if not data and not args.print_only:
        raise SystemExit(f"Converted output missing/empty: {host_out}")

    play_cmd = None
    if not args.no_play:
        if args.mode == "mjpeg":
            play_cmd = f"video mjpeg {args.edge_path}"
        else:
            play_cmd = f"video raw {args.edge_path} {args.size} {args.fps}"

    upload_cmds = build_upload_commands(args.edge_path, data, args.chunk_bytes, play_cmd)

    if args.print_only:
        print("Conversion command:")
        print("  " + " ".join(convert_cmd))
        if not data:
            print("Note: converted output file not found yet; upload chunk commands omitted.")
            print(f"Expected converted file: {host_out}")
            if play_cmd:
                print("NexusAI OS playback command:")
                print(play_cmd)
            return 0
        print("NexusAI OS upload/play commands:")
        for c in upload_cmds:
            print(c)
        return 0

    # 2+3) Upload and optionally play through existing SSH client helper
    payload = "\n".join(upload_cmds) + "\n"
    subprocess.run(
        ["python3", "tools/ssh_client.py", args.ssh_host, str(args.ssh_port)],
        input=payload.encode("utf-8"),
        check=True,
    )

    print(f"Uploaded {len(data)} bytes to {args.edge_path}")
    if play_cmd:
        print(f"Playback command executed: {play_cmd}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
