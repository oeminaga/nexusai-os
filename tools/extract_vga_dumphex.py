#!/usr/bin/env python3

import argparse
import re
import shutil
import subprocess
import sys
from pathlib import Path


BEGIN_RE = re.compile(r"vga dumphex begin width=(\d+) height=(\d+)")
CAPTURE_RE = re.compile(r"BOOT_WIDGET_CAPTURE_([A-Z0-9_]+)")
TARGET_RE = re.compile(r"GUI_WIDGET_TAB .*target=([^\s]+)")
HEX_RE = re.compile(r"[0-9a-fA-F]+")
SLUG_RE = re.compile(r"[^a-z0-9]+")


def slugify(value):
    slug = SLUG_RE.sub("-", value.lower()).strip("-")
    return slug or "frame"


def write_ppm(path, width, height, payload):
    with path.open("wb") as handle:
        handle.write(f"P6\n{width} {height}\n255\n".encode("ascii"))
        handle.write(payload)


def convert_ppm_to_png(ppm_path, png_path, payload, width, height):
    try:
        from PIL import Image  # type: ignore
    except ImportError:
        Image = None

    if Image is not None:
        image = Image.frombytes("RGB", (width, height), payload)
        image.save(png_path)
        return

    sips = shutil.which("sips")
    if sips is None:
        raise RuntimeError("--png requires Pillow or the macOS sips command")

    subprocess.run(
        [sips, "-s", "format", "png", str(ppm_path), "--out", str(png_path)],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )


def parse_captures(lines):
    captures = []
    last_capture = None
    last_target = None
    index = 0

    while index < len(lines):
        line = lines[index].strip()

        capture_match = CAPTURE_RE.search(line)
        if capture_match:
            last_capture = capture_match.group(1)

        target_match = TARGET_RE.search(line)
        if target_match:
            last_target = target_match.group(1)

        begin_match = BEGIN_RE.search(line)
        if begin_match is None:
            index += 1
            continue

        width = int(begin_match.group(1))
        height = int(begin_match.group(2))
        expected_hex_chars = width * height * 3 * 2

        hex_parts = []
        hex_chars = 0
        cursor = index + 1

        while cursor < len(lines) and hex_chars < expected_hex_chars:
            candidate = lines[cursor].strip()
            if HEX_RE.fullmatch(candidate):
                hex_parts.append(candidate)
                hex_chars += len(candidate)
            cursor += 1

        hex_data = "".join(hex_parts)
        if len(hex_data) < expected_hex_chars:
            raise RuntimeError(
                f"capture starting at line {index + 1} is incomplete: "
                f"expected {expected_hex_chars} hex chars, found {len(hex_data)}"
            )

        payload = bytes.fromhex(hex_data[:expected_hex_chars])
        label_parts = []
        if last_capture:
            label_parts.append(last_capture)
        if last_target:
            label_parts.append(last_target)
        label = "-".join(label_parts) if label_parts else f"frame-{len(captures) + 1:02d}"
        captures.append((label, width, height, payload))
        last_target = None
        index = cursor

    return captures


def main(argv=None):
    parser = argparse.ArgumentParser(description="Extract vga dumphex framebuffer captures from a serial log")
    parser.add_argument("--input", required=True, help="Path to the serial log containing vga dumphex output")
    parser.add_argument("--output-dir", required=True, help="Directory to write extracted images into")
    parser.add_argument("--png", action="store_true", help="Also write PNG files when Pillow or macOS sips is available")
    parser.add_argument(
        "--keep-ppm",
        action="store_true",
        help="Keep the intermediate PPM files when --png is used",
    )
    args = parser.parse_args(argv)

    input_path = Path(args.input)
    output_dir = Path(args.output_dir)
    output_dir.mkdir(parents=True, exist_ok=True)

    lines = input_path.read_text(encoding="utf-8", errors="replace").splitlines()
    captures = parse_captures(lines)
    if not captures:
        raise RuntimeError("no vga dumphex captures were found")

    wrote_any = False
    for index, (label, width, height, payload) in enumerate(captures, start=1):
        stem = f"{index:02d}-{slugify(label)}"
        ppm_path = output_dir / f"{stem}.ppm"
        write_ppm(ppm_path, width, height, payload)

        if args.png:
            png_path = output_dir / f"{stem}.png"
            convert_ppm_to_png(ppm_path, png_path, payload, width, height)
            if not args.keep_ppm:
                ppm_path.unlink(missing_ok=True)
            print(f"wrote {png_path} ({width}x{height})")
        else:
            print(f"wrote {ppm_path} ({width}x{height})")
        wrote_any = True

    return 0 if wrote_any else 1


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except RuntimeError as exc:
        print(f"error: {exc}", file=sys.stderr)
        raise SystemExit(1)
