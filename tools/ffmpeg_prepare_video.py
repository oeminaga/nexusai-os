#!/usr/bin/env python3
"""Prepare host video files for NexusAI OS console playback.

This tool converts common input media (mp4/mkv/mov/...) using ffmpeg into
formats currently supported by NexusAI OS CLI video playback:
- MJPEG stream file  -> `video mjpeg <path>`
- Raw RGB888 frames  -> `video raw <path> <WxH> <fps>`

It prints the exact NexusAI OS command to run after conversion.
"""

from __future__ import annotations

import argparse
import shutil
import subprocess
from pathlib import Path


def parse_size(size: str) -> tuple[int, int]:
    lowered = size.lower()
    if "x" not in lowered:
        raise argparse.ArgumentTypeError("size must be WIDTHxHEIGHT, e.g. 320x240")
    w_str, h_str = lowered.split("x", 1)
    try:
        w = int(w_str)
        h = int(h_str)
    except ValueError as exc:
        raise argparse.ArgumentTypeError("size must be numeric WIDTHxHEIGHT") from exc
    if w <= 0 or h <= 0:
        raise argparse.ArgumentTypeError("size dimensions must be > 0")
    return w, h


def build_ffmpeg_cmd(
    ffmpeg_bin: str,
    input_path: Path,
    output_path: Path,
    mode: str,
    size: tuple[int, int],
    fps: int,
    hwaccel: str,
) -> list[str]:
    w, h = size
    vf = f"scale={w}:{h}"

    cmd = [ffmpeg_bin, "-y"]
    if hwaccel == "videotoolbox":
        # macOS hardware-accelerated decode path.
        cmd.extend(["-hwaccel", "videotoolbox"])

    cmd.extend(["-i", str(input_path), "-vf", vf, "-r", str(fps)])

    if mode == "mjpeg":
        cmd.extend(["-c:v", "mjpeg", str(output_path)])
        return cmd

    # raw rgb888
    cmd.extend(["-pix_fmt", "rgb24", "-f", "rawvideo", str(output_path)])
    return cmd


def main() -> int:
    parser = argparse.ArgumentParser(description="Convert videos to NexusAI OS-playable formats via ffmpeg")
    parser.add_argument("--input", required=True, help="Input host video path (mp4/mkv/mov/...)" )
    parser.add_argument(
        "--mode",
        choices=["mjpeg", "raw"],
        default="mjpeg",
        help="Output format for NexusAI OS playback",
    )
    parser.add_argument(
        "--size",
        default="320x240",
        help="Output frame size WIDTHxHEIGHT (default: 320x240)",
    )
    parser.add_argument("--fps", type=int, default=24, help="Output fps (default: 24)")
    parser.add_argument(
        "--output",
        help="Host output path. Defaults to .state/video_out.(mjpeg|rgb)",
    )
    parser.add_argument(
        "--edge-path",
        default="/videos/video_out.mjpeg",
        help="NexusAI OS filesystem path where you will place the output file",
    )
    parser.add_argument(
        "--ffmpeg-bin",
        default="ffmpeg",
        help="ffmpeg binary name/path (default: ffmpeg)",
    )
    parser.add_argument(
        "--hwaccel",
        choices=["none", "videotoolbox"],
        default="none",
        help="Enable ffmpeg hardware-accelerated decode path (macOS: videotoolbox)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print ffmpeg command and NexusAI OS playback command without running conversion",
    )
    args = parser.parse_args()

    if args.fps <= 0:
        parser.error("--fps must be > 0")

    input_path = Path(args.input)
    if not input_path.exists():
        parser.error(f"input not found: {input_path}")

    size = parse_size(args.size)

    out_default = Path(".state") / ("video_out.mjpeg" if args.mode == "mjpeg" else "video_out.rgb")
    output_path = Path(args.output) if args.output else out_default
    output_path.parent.mkdir(parents=True, exist_ok=True)

    ffmpeg_cmd = build_ffmpeg_cmd(
        ffmpeg_bin=args.ffmpeg_bin,
        input_path=input_path,
        output_path=output_path,
        mode=args.mode,
        size=size,
        fps=args.fps,
        hwaccel=args.hwaccel,
    )

    if not args.dry_run:
        if shutil.which(args.ffmpeg_bin) is None:
            parser.error(f"ffmpeg binary not found: {args.ffmpeg_bin}")
        subprocess.run(ffmpeg_cmd, check=True)  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- host developer tool; binary path comes from the developer's own environment

    print("Host output:", output_path)
    print("ffmpeg command:")
    print("  " + " ".join(ffmpeg_cmd))
    print("hardware accel:", args.hwaccel)

    w, h = size
    if args.mode == "mjpeg":
        edge_cmd = f"video mjpeg {args.edge_path}"
    else:
        edge_cmd = f"video raw {args.edge_path} {w}x{h} {args.fps}"

    print("NexusAI OS playback command:")
    print("  " + edge_cmd)
    print("Note: copy host output file to the NexusAI OS path before playback.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
