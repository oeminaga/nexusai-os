#!/usr/bin/env python3
"""Generate NexusAI OS CLI commands for console video playback."""

import argparse


def main() -> int:
    parser = argparse.ArgumentParser(description="NexusAI OS console video command helper")
    sub = parser.add_subparsers(dest="mode", required=True)

    sub.add_parser("demo", help="Play embedded demo once")

    p_mjpeg = sub.add_parser("mjpeg", help="Play MJPEG file from NexusAI OS filesystem")
    p_mjpeg.add_argument("path", help="Path in NexusAI OS filesystem (example: /videos/test.mjpeg)")

    p_raw = sub.add_parser("raw", help="Play raw RGB888 frames from NexusAI OS filesystem")
    p_raw.add_argument("path", help="Path in NexusAI OS filesystem (example: /videos/test.rgb)")
    p_raw.add_argument("size", help="Frame size as WIDTHxHEIGHT (example: 320x240)")
    p_raw.add_argument("--fps", type=int, default=30, help="Playback fps (default: 30)")

    args = parser.parse_args()

    if args.mode == "demo":
        print("video demo")
    elif args.mode == "mjpeg":
        print(f"video mjpeg {args.path}")
    elif args.mode == "raw":
        print(f"video raw {args.path} {args.size} {args.fps}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
