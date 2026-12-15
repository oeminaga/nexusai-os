#!/usr/bin/env python3
"""Stream MacBook camera, a host video file, or an internet URL to a running NexusAI OS guest.

Uses ffmpeg on the host to capture frames from the camera (AVFoundation),
transcode a local video file, or download+transcode a remote URL into MJPEG,
then uploads the result to the guest via SSH and launches playback.

Usage examples:

  # Stream live camera (3 seconds, 320x240 @ 10fps):
  python3 tools/camera_stream_to_guest.py --camera

  # Stream a specific host video file:
  python3 tools/camera_stream_to_guest.py --input ~/Videos/sample.mp4

  # Stream from an internet URL:
  python3 tools/camera_stream_to_guest.py --url https://example.com/video.mp4

  # With Makefile:
  make camera-stream                          # live camera, default settings
  make video-stream VIDEO_IN=~/Videos/clip.mp4  # host video file
  make url-stream                              # Big Buck Bunny test clip
  make url-stream VIDEO_URL=https://example.com/clip.mp4
"""

from __future__ import annotations

import argparse
import binascii
import subprocess
import sys
import tempfile
from pathlib import Path


def ffmpeg_capture_camera(
    output: Path,
    device: str = "0",
    size: str = "320x240",
    fps: int = 10,
    duration: float = 3.0,
) -> None:
    """Capture from the Mac camera via AVFoundation into an MJPEG file."""
    w, h = size.split("x")
    cmd = [
        "ffmpeg", "-y",
        "-f", "avfoundation",
        "-framerate", str(fps),
        "-video_size", f"{w}x{h}",
        "-i", f"{device}:none",
        "-t", str(duration),
        "-c:v", "mjpeg",
        "-q:v", "5",
        str(output),
    ]
    print(f"[camera-stream] Capturing {duration}s from camera device {device} ...")
    print(f"[camera-stream] cmd: {' '.join(cmd)}")
    subprocess.run(cmd, check=True, capture_output=True)
    print(f"[camera-stream] Captured -> {output} ({output.stat().st_size} bytes)")


def ffmpeg_convert_video(
    input_path: Path,
    output: Path,
    size: str = "320x240",
    fps: int = 10,
    duration: float = 5.0,
) -> None:
    """Convert a host video file segment to MJPEG."""
    w, h = size.split("x")
    cmd = [
        "ffmpeg", "-y",
        "-hwaccel", "videotoolbox",
        "-i", str(input_path),
        "-t", str(duration),
        "-vf", f"scale={w}:{h}",
        "-r", str(fps),
        "-c:v", "mjpeg",
        "-q:v", "5",
        str(output),
    ]
    print(f"[camera-stream] Converting {input_path} ({duration}s) ...")
    print(f"[camera-stream] cmd: {' '.join(cmd)}")
    subprocess.run(cmd, check=True, capture_output=True)
    print(f"[camera-stream] Converted -> {output} ({output.stat().st_size} bytes)")


def ffmpeg_download_url(
    url: str,
    output: Path,
    size: str = "320x240",
    fps: int = 10,
    duration: float = 5.0,
) -> None:
    """Download a video from a URL and transcode to MJPEG via ffmpeg."""
    w, h = size.split("x")
    cmd = [
        "ffmpeg", "-y",
        "-i", url,
        "-t", str(duration),
        "-vf", f"scale={w}:{h}",
        "-r", str(fps),
        "-c:v", "mjpeg",
        "-q:v", "5",
        "-an",
        str(output),
    ]
    print(f"[url-stream] Downloading {url} ({duration}s) ...")
    print(f"[url-stream] cmd: {' '.join(cmd)}")
    result = subprocess.run(cmd, capture_output=True)
    if result.returncode != 0:
        stderr = result.stderr.decode("utf-8", errors="replace")
        raise RuntimeError(f"ffmpeg failed (exit {result.returncode}):\n{stderr}")
    print(f"[url-stream] Downloaded -> {output} ({output.stat().st_size} bytes)")


def upload_and_play(
    data: bytes,
    edge_path: str,
    ssh_host: str,
    ssh_port: int,
    chunk_bytes: int,
    play_cmd: str | None,
) -> None:
    """Upload binary to guest via SSH hex commands, then play."""
    cmds: list[str] = []
    d = edge_path.rsplit("/", 1)
    parent = d[0] if len(d) > 1 and d[0] else "/"
    if parent != "/":
        cmds.append(f"mkdir {parent}")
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

    print(f"[camera-stream] Uploading {len(data)} bytes to {edge_path} "
          f"({len(cmds)} commands, {chunk_bytes}B chunks) ...")
    payload = "\n".join(cmds) + "\n"
    subprocess.run(
        ["python3", "tools/ssh_client.py", ssh_host, str(ssh_port)],
        input=payload.encode("utf-8"),
        check=True,
    )
    print("[camera-stream] Done.")


def main() -> int:
    p = argparse.ArgumentParser(
        description="Stream MacBook camera or host video to NexusAI OS guest")
    src = p.add_mutually_exclusive_group(required=True)
    src.add_argument("--camera", action="store_true",
                     help="Capture from MacBook camera (AVFoundation device)")
    src.add_argument("--input", type=str,
                     help="Host video file to convert and push")
    src.add_argument("--url", type=str,
                     help="Internet video URL to download, transcode, and push")

    p.add_argument("--device", default="0",
                   help="AVFoundation camera device index (default: 0)")
    p.add_argument("--size", default="320x240",
                   help="Output frame size WxH (default: 320x240)")
    p.add_argument("--fps", type=int, default=10,
                   help="Frame rate (default: 10)")
    p.add_argument("--duration", type=float, default=3.0,
                   help="Capture/clip duration in seconds (default: 3.0)")
    p.add_argument("--edge-path", default="/videos/camera_stream.mjpeg",
                   help="Guest filesystem destination")
    p.add_argument("--ssh-host", default="127.0.0.1")
    p.add_argument("--ssh-port", type=int, default=2222)
    p.add_argument("--chunk-bytes", type=int, default=24)
    p.add_argument("--no-play", action="store_true",
                   help="Upload only, do not start playback")
    p.add_argument("--gui", action="store_true",
                   help="Launch gui interactive instead of video mjpeg")
    p.add_argument("--dry-run", action="store_true",
                   help="Print ffmpeg command without executing")
    args = p.parse_args()

    state_dir = Path(".state")
    state_dir.mkdir(exist_ok=True)

    mjpeg_path = state_dir / "camera_capture.mjpeg"

    if args.camera:
        if args.dry_run:
            print(f"[camera-stream] Would capture from device {args.device} "
                  f"at {args.size} {args.fps}fps for {args.duration}s")
            return 0
        ffmpeg_capture_camera(
            mjpeg_path,
            device=args.device,
            size=args.size,
            fps=args.fps,
            duration=args.duration,
        )
    elif args.input:
        input_path = Path(args.input)
        if not input_path.exists():
            print(f"[camera-stream] Error: input file not found: {input_path}",
                  file=sys.stderr)
            return 1
        if args.dry_run:
            print(f"[camera-stream] Would convert {input_path} "
                  f"at {args.size} {args.fps}fps for {args.duration}s")
            return 0
        ffmpeg_convert_video(
            input_path, mjpeg_path,
            size=args.size,
            fps=args.fps,
            duration=args.duration,
        )
    else:
        # --url
        if args.dry_run:
            print(f"[url-stream] Would download {args.url} "
                  f"at {args.size} {args.fps}fps for {args.duration}s")
            return 0
        ffmpeg_download_url(
            args.url, mjpeg_path,
            size=args.size,
            fps=args.fps,
            duration=args.duration,
        )

    data = mjpeg_path.read_bytes()
    if not data:
        print("[camera-stream] Error: captured file is empty", file=sys.stderr)
        return 1

    play_cmd = None
    if not args.no_play:
        if args.gui:
            play_cmd = f"gui interactive {args.edge_path}"
        else:
            play_cmd = f"video mjpeg {args.edge_path}"

    upload_and_play(
        data, args.edge_path,
        ssh_host=args.ssh_host,
        ssh_port=args.ssh_port,
        chunk_bytes=args.chunk_bytes,
        play_cmd=play_cmd,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
