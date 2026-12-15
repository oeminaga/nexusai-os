#!/usr/bin/env python3
"""Live-stream the MacBook Pro camera to a running NexusAI OS guest.

Captures from the Mac camera using ffmpeg, converts each frame to raw
RGB888, and streams frames via a direct TCP binary connection to the
guest's camera-stream service (port 9000).

Architecture:
  Host: ffmpeg (AVFoundation) -> raw RGB24 frames -> TCP socket -> guest
  Guest: camstream service receives frames -> inject_frame() -> display

Protocol:
  1. Connect TCP to guest port 9000
  2. Send 8-byte header: magic(4) + width(2) + height(2) (all LE)
  3. Continuously send raw RGB888 frames (w*h*3 bytes each)

Usage:
  # Terminal 1: start the OS
  make run

  # Terminal 2: start live streaming
  make live-camera
"""

from __future__ import annotations

import argparse
import os
import signal
import socket
import struct
import subprocess
import sys
import time
import select


MAGIC_V1 = b'\xCA\xFE\x00\x01'  # raw RGB
MAGIC_V2 = b'\xCA\xFE\x00\x02'  # MJPEG (length-prefixed JPEG frames)
MAGIC_V3 = b'\xCA\xFE\x00\x03'  # UDP MJPEG (fragmented datagrams)
UDP_FRAME_HDR = 14
UDP_FRAG_PAYLOAD = 1386  # must match guest camstream FRAG_PAYLOAD_MAX
MAX_UDP_FRAGMENTS = 1024


def send_udp_jpeg_frame(sock: socket.socket, host: str, port: int, seq: int, width: int,
                        height: int, jpeg_data: bytes) -> tuple[int, int]:
    total = (len(jpeg_data) + UDP_FRAG_PAYLOAD - 1) // UDP_FRAG_PAYLOAD
    if total <= 0:
        return seq, 0
    if total > MAX_UDP_FRAGMENTS:
        # Guest protocol supports a bounded fragment count.
        return seq, 1

    for frag_idx in range(total):
        off = frag_idx * UDP_FRAG_PAYLOAD
        frag = jpeg_data[off:off + UDP_FRAG_PAYLOAD]
        hdr = (
            MAGIC_V3
            + struct.pack('<H', seq & 0xFFFF)
            + struct.pack('<H', width)
            + struct.pack('<H', height)
            + struct.pack('<H', total)
            + struct.pack('<H', frag_idx)
        )
        sock.sendto(hdr + frag, (host, port))
    return (seq + 1) & 0xFFFF, 0


def choose_avfoundation_fps_candidates(requested_fps: int) -> list[int]:
    # External HDMI capture devices commonly expose 60 fps while built-in
    # laptop cameras usually top out at 30 fps. Prefer the lowest capture
    # rate that can satisfy the requested output cadence, then fall back.
    candidates: list[int] = []

    def add(candidate: int) -> None:
        if candidate > 0 and candidate not in candidates:
            candidates.append(candidate)

    if requested_fps >= 45:
        add(60)
        add(30)
    elif requested_fps >= 15:
        add(30)
        add(60)
    else:
        add(30)
        add(15)
        add(60)

    add(15)
    return candidates


def parse_size(size: str) -> tuple[int, int]:
    width_str, height_str = size.split("x", 1)
    return int(width_str), int(height_str)


def format_size(width: int, height: int) -> str:
    return f"{width}x{height}"


def build_video_filter(
    capture_size: str,
    output_width: int,
    output_height: int,
    filter_preset: str,
) -> str:
    filters = ["hflip"]
    if capture_size != format_size(output_width, output_height):
        filters.append(f"scale={output_width}:{output_height}:flags=lanczos")

    preset = filter_preset.strip().lower()
    if preset == "detail4k":
        filters.append("unsharp=3:3:0.35:3:3:0.0")
    elif preset == "crisp":
        filters.append("unsharp=5:5:0.8:5:5:0.0")
    elif preset == "soft":
        filters.append("unsharp=3:3:0.25:3:3:0.0")

    return ",".join(filters)


def candidate_capture_sizes(requested_size: str, output_size: str, requested_fps: int) -> list[str]:
    requested_w, requested_h = parse_size(requested_size)
    output_w, output_h = parse_size(output_size)
    aspect = output_w / output_h if output_h else 16 / 9

    candidates: list[str] = []

    def add_size(width: int, height: int) -> None:
        if width <= 0 or height <= 0:
            return
        size = format_size(width, height)
        if size not in candidates:
            candidates.append(size)

    add_size(requested_w, requested_h)
    add_size(output_w, output_h)

    widescreen_modes = [
        (3840, 2160, 30),
        (2560, 1440, 30),
        (1920, 1080, 60),
        (1920, 1080, 30),
        (1280, 720, 60),
        (1280, 720, 30),
        (1024, 576, 60),
        (1024, 576, 30),
        (640, 360, 60),
        (640, 360, 30),
    ]
    standard_modes = [
        (1280, 960, 30),
        (960, 720, 30),
        (800, 600, 30),
        (640, 480, 30),
    ]

    mode_pool = widescreen_modes if abs(aspect - (16 / 9)) < 0.2 else standard_modes + widescreen_modes
    preferred_fps = choose_avfoundation_fps_candidates(requested_fps)

    for fps in preferred_fps:
        for width, height, max_fps in mode_pool:
            if fps <= max_fps:
                add_size(width, height)

    return candidates


def probe_avfoundation_mode(
    args: argparse.Namespace,
    use_mjpeg: bool,
    width: int,
    height: int,
    cap_size: str,
    cap_fps: int,
) -> tuple[bool, str]:
    proc = subprocess.Popen(
        build_ffmpeg_cmd(args, use_mjpeg, width, height, cap_fps, cap_size),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    try:
        proc.wait(timeout=1.2)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=1.0)
        return True, ""

    stderr_out = proc.stderr.read().decode(errors="replace").strip()
    return False, stderr_out


def select_avfoundation_mode(
    args: argparse.Namespace,
    use_mjpeg: bool,
    width: int,
    height: int,
) -> tuple[str, int, str]:
    requested_cap_size = args.capture_size if args.capture_size else args.size
    last_stderr = ""

    capture_sizes = candidate_capture_sizes(requested_cap_size, args.size, args.fps)
    fps_candidates = choose_avfoundation_fps_candidates(args.fps)

    for cap_size in capture_sizes:
        for cap_fps in fps_candidates:
            print(f"[live-camera] Probing camera mode {cap_size}@{cap_fps}fps...")
            ok, stderr_out = probe_avfoundation_mode(
                args, use_mjpeg, width, height, cap_size, cap_fps,
            )
            if ok:
                return cap_size, cap_fps, last_stderr
            if stderr_out:
                last_stderr = stderr_out

    return requested_cap_size, 0, last_stderr


def build_ffmpeg_cmd(
    args: argparse.Namespace,
    use_mjpeg: bool,
    width: int,
    height: int,
    cap_fps: int | None,
    cap_size: str | None = None,
) -> list[str]:
    base_cmd = [
        "ffmpeg",
        "-fflags", "nobuffer",
        "-flags", "low_delay",
        "-avioflags", "direct",
        "-probesize", "32",
        "-analyzeduration", "0",
    ]
    if args.test:
        if use_mjpeg:
            cmd = base_cmd + [
                "-re",
                "-f", "lavfi",
                "-i", f"testsrc=size={args.size}:rate={args.fps}",
                "-fps_mode", "passthrough",
                "-c:v", "mjpeg",
                "-threads", "1",
                "-q:v", str(args.quality),
                "-flush_packets", "1",
                "-f", "image2pipe",
                "-v", "error",
                "pipe:1",
            ]
        else:
            cmd = base_cmd + [
                "-re",
                "-f", "lavfi",
                "-i", f"testsrc=size={args.size}:rate={args.fps}",
                "-pix_fmt", "rgb24",
                "-flush_packets", "1",
                "-f", "rawvideo",
                "-v", "error",
                "pipe:1",
            ]
    else:
        if cap_fps is None:
            raise ValueError("cap_fps is required for AVFoundation capture")
        cap_size = cap_size if cap_size is not None else (
            args.capture_size if args.capture_size else args.size
        )
        vf = build_video_filter(cap_size, width, height, args.filter_preset)
        vf_args = ["-vf", vf]
        if use_mjpeg:
            cmd = base_cmd + [
                "-f", "avfoundation",
                "-thread_queue_size", "2",
                "-pixel_format", "nv12",
                "-framerate", str(cap_fps),
                "-video_size", cap_size,
                "-i", f"{args.device}:none",
                *vf_args,
                "-fps_mode", "passthrough",
                "-c:v", "mjpeg",
                "-threads", "1",
                "-q:v", str(args.quality),
                "-flush_packets", "1",
                "-f", "image2pipe",
                "-v", "error",
                "pipe:1",
            ]
        else:
            cmd = base_cmd + [
                "-f", "avfoundation",
                "-thread_queue_size", "2",
                "-pixel_format", "nv12",
                "-framerate", str(cap_fps),
                "-video_size", cap_size,
                "-i", f"{args.device}:none",
                *vf_args,
                "-fps_mode", "passthrough",
                "-pix_fmt", "rgb24",
                "-flush_packets", "1",
                "-f", "rawvideo",
                "-v", "error",
                "pipe:1",
            ]

    if args.duration > 0:
        cmd.insert(1, "-t")
        cmd.insert(2, str(args.duration))
    return cmd


def main() -> int:
    p = argparse.ArgumentParser(
        description="Live-stream MacBook camera to NexusAI OS guest")
    p.add_argument("--device", default="0",
                   help="AVFoundation camera device index (default: 0)")
    p.add_argument("--size", default="160x120",
                   help="Frame size WxH (default: 160x120)")
    p.add_argument("--fps", type=int, default=5,
                   help="Capture FPS (default: 5)")
    p.add_argument("--duration", type=float, default=0,
                   help="Duration in seconds (0 = indefinite, default: 0)")
    p.add_argument("--host", default="127.0.0.1",
                   help="Guest TCP host (default: 127.0.0.1)")
    p.add_argument("--port", type=int, default=9000,
                   help="Guest camera stream port (default: 9000)")
    p.add_argument("--udp", action="store_true",
                   help="Use UDP MJPEG transport (camstream v3) instead of TCP")
    p.add_argument("--udp-port", type=int, default=9001,
                   help="Guest UDP camera stream port (default: 9001)")
    p.add_argument("--test", action="store_true",
                   help="Use ffmpeg test pattern instead of real camera")
    p.add_argument("--raw", action="store_true",
                   help="Send raw RGB frames instead of MJPEG (slower)")
    p.add_argument("--quality", type=int, default=2,
                   help="JPEG quality 1-31 (lower=better, default: 2)")
    p.add_argument("--capture-size", default=None,
                   help="Camera capture resolution WxH (default: same as --size). "
                        "Use e.g. --capture-size 3840x2160 --size 960x540 to "
                        "capture at 4K and scale down for streaming.")
    p.add_argument("--filter-preset", default="none",
                   choices=["none", "detail4k", "crisp", "soft"],
                   help="Host-side detail enhancement filter preset.")
    p.add_argument("--dry-run", action="store_true")
    args = p.parse_args()

    w, h = parse_size(args.size)
    frame_bytes = w * h * 3
    use_udp = args.udp
    target_port = args.udp_port if use_udp else args.port
    transport = "UDP" if use_udp else "TCP"

    if args.dry_run:
        print(f"[live-camera] Would stream {args.size} @ {args.fps}fps "
              f"from device {args.device} to {args.host}:{target_port} ({transport})")
        print(f"[live-camera] Frame size: {frame_bytes} bytes")
        return 0

    use_mjpeg = not args.raw
    if use_udp and args.raw:
        print("[live-camera] ERROR: --udp supports MJPEG only (do not use --raw)")
        return 1

    print(f"[live-camera] Streaming {args.size} @ {args.fps}fps "
          f"from camera device {args.device}")
    mode_str = "MJPEG" if use_mjpeg else "raw RGB"
    print(f"[live-camera] Target: {args.host}:{target_port} "
          f"({transport} {mode_str}, {frame_bytes} bytes/frame raw)")
    print(f"[live-camera] Press Ctrl+C to stop")

    if use_udp:
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 4 * 1024 * 1024)
        except OSError:
            pass
        seq = 0
    else:
        # Connect to guest camera stream service (TCP)
        sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            sock.connect((args.host, args.port))
        except ConnectionRefusedError:
            print(f"[live-camera] ERROR: Cannot connect to {args.host}:{args.port}")
            print("[live-camera] Make sure the OS is running with: make run")
            return 1

        # Send protocol header (v2 for MJPEG, v1 for raw)
        magic = MAGIC_V2 if use_mjpeg else MAGIC_V1
        header = magic + struct.pack('<HH', w, h)
        sock.sendall(header)
        print(f"[live-camera] Connected, header sent ({mode_str})")

        # Enlarge the TCP send buffer so the kernel can queue more data.
        try:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 2 * 1024 * 1024)
        except OSError:
            pass

        # Switch to non-blocking for frame data — enables frame dropping
        # when the network can't keep up.
        if use_mjpeg:
            sock.setblocking(False)

    selected_cap_fps: int | None = None
    ffmpeg_proc: subprocess.Popen[bytes] | None = None

    if args.test:
        print("[live-camera] Starting ffmpeg test source...")
        ffmpeg_proc = subprocess.Popen(
            build_ffmpeg_cmd(args, use_mjpeg, w, h, None),  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- host developer tool; binary path comes from the developer's own environment
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
    else:
        selected_cap_size, selected_cap_fps, last_stderr = select_avfoundation_mode(
            args, use_mjpeg, w, h,
        )

        if selected_cap_fps > 0:
            print(
                f"[live-camera] Starting ffmpeg capture with {selected_cap_size} "
                f"at {selected_cap_fps}fps..."
            )
            ffmpeg_proc = subprocess.Popen(
                build_ffmpeg_cmd(  # nosemgrep: python.lang.security.audit.dangerous-subprocess-use-tainted-env-args.dangerous-subprocess-use-tainted-env-args -- host developer tool; binary path comes from the developer's own environment
                    args,
                    use_mjpeg,
                    w,
                    h,
                    selected_cap_fps,
                    selected_cap_size,
                ),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )

        if ffmpeg_proc is None or selected_cap_fps is None or selected_cap_fps <= 0:
            print("[live-camera] ERROR: ffmpeg could not open the selected camera")
            if last_stderr:
                print("[live-camera] ffmpeg error output:")
                for line in last_stderr.splitlines():
                    print(f"[live-camera]   {line}")
            return 1

        effective_fps = min(args.fps, selected_cap_fps)
        print(
            f"[live-camera] Using AVFoundation capture {selected_cap_size}@{selected_cap_fps}fps "
            f"-> stream output {args.size}@{effective_fps}fps"
        )

    if ffmpeg_proc.stdout is not None:
        os.set_blocking(ffmpeg_proc.stdout.fileno(), False)

    # Wait for first data with a timeout — camera permission dialogs on macOS
    # can block ffmpeg indefinitely without producing any output or error.
    if not args.test:
        CAMERA_TIMEOUT = 10  # seconds
        print(f"[live-camera] Waiting for camera (timeout {CAMERA_TIMEOUT}s)...")
        ready, _, _ = select.select([ffmpeg_proc.stdout], [], [], CAMERA_TIMEOUT)
        if not ready:
            ffmpeg_proc.kill()
            ffmpeg_proc.wait()
            sock.close()
            stderr_out = ffmpeg_proc.stderr.read().decode(errors="replace").strip()
            print("\n[live-camera] ERROR: Camera did not produce frames within "
                  f"{CAMERA_TIMEOUT}s.")
            print("[live-camera] This usually means the host app (Terminal / VS Code)")
            print("[live-camera] does not have camera permission on macOS.")
            print("[live-camera]")
            print("[live-camera] Fix: System Settings > Privacy & Security > Camera")
            print("[live-camera]       → enable the app running this command")
            print("[live-camera]")
            print("[live-camera] Or use test pattern: make live-camera-test")
            if stderr_out:
                print(f"[live-camera] ffmpeg stderr: {stderr_out}")
            return 1

    stop = False

    def _sigint(sig, frame):
        nonlocal stop
        stop = True

    signal.signal(signal.SIGINT, _sigint)

    frames_sent = 0
    frames_dropped = 0
    total_bytes = 0
    t0 = time.monotonic()
    large_frame_mode = frame_bytes >= 3840 * 2160 * 3
    pipe_read_size = 1024 * 1024 if large_frame_mode else 131072
    select_timeout = 0.05 if large_frame_mode else 0.25

    # Pending send buffer for non-blocking TCP — holds unsent portion of
    # the current frame.  When a new JPEG arrives and pending data remains,
    # the new frame is dropped to maintain real-time delivery.
    _send_buf = bytearray()

    def _drain():
        """Try to flush _send_buf without blocking.  Returns True if empty."""
        nonlocal _send_buf, stop
        while _send_buf:
            try:
                n = sock.send(_send_buf)
                if n > 0:
                    _send_buf = _send_buf[n:]
            except BlockingIOError:
                return False
            except (BrokenPipeError, ConnectionResetError):
                print("\n[live-camera] Connection lost")
                stop = True
                return False
        return True

    # Frame send with per-frame deadline.  Uses blocking mode with a tight
    # timeout so we can push the full JPEG in one call without spinning,
    # but still skip the frame if TCP can't drain fast enough.
    _frame_timeout = 1.0 / args.fps  # e.g. 16.6ms at 60fps

    def _send_frame(jpeg_data: bytes) -> bool:
        """Send length-prefixed JPEG.  Returns True on success, False=drop."""
        nonlocal stop
        frame_header = struct.pack('<I', len(jpeg_data))
        payload = frame_header + jpeg_data
        deadline = time.monotonic() + _frame_timeout
        sent = 0
        while sent < len(payload):
            remaining_time = deadline - time.monotonic()
            if remaining_time <= 0:
                return False  # deadline exceeded → drop
            try:
                ready = select.select([], [sock], [], min(remaining_time, 0.004))
                if not ready[1]:
                    continue
                n = sock.send(payload[sent:])
                if n > 0:
                    sent += n
            except BlockingIOError:
                continue
            except (BrokenPipeError, ConnectionResetError):
                print("\n[live-camera] Connection lost")
                stop = True
                return False
        return True

    try:
        if use_mjpeg:
            # ── Unified select loop ──────────────────────────────────────
            # Interleave pipe reading and socket writing in a single select()
            # so we drain ffmpeg at full speed AND pace sends to the guest's
            # consumption rate.  Only the freshest complete JPEG is ever sent;
            # older frames are counted as "skipped" (not real network drops).
            pipe_buf = bytearray()
            latest_jpeg = None       # latest complete JPEG bytes
            pending_payload = b''    # what we're currently pushing to TCP
            pending_offset = 0
            pipe_fd = ffmpeg_proc.stdout

            while not stop:
                rlist = [pipe_fd]
                wlist = [sock] if pending_payload else []
                ready_r, ready_w, _ = select.select(rlist, wlist, [], select_timeout)

                if not ready_r and not ready_w:
                    if ffmpeg_proc.poll() is not None:
                        break
                    continue

                # ── 1. Always drain the pipe first ───────────────────────
                if pipe_fd in ready_r:
                    try:
                        chunk = pipe_fd.read(pipe_read_size)
                    except BlockingIOError:
                        chunk = b''
                    if not chunk:
                        if ffmpeg_proc.poll() is not None:
                            break
                    else:
                        pipe_buf.extend(chunk)
                        # Consume any additional ready data (non-blocking)
                        while True:
                            r2, _, _ = select.select([pipe_fd], [], [], 0)
                            if not r2:
                                break
                            try:
                                more = pipe_fd.read(pipe_read_size)
                            except BlockingIOError:
                                break
                            if not more:
                                break
                            pipe_buf.extend(more)

                    # Extract the latest complete JPEG from the pipe buffer.
                    # Skip all older complete frames (they're stale).
                    new_jpeg = None
                    skipped = 0
                    while True:
                        start = pipe_buf.find(b'\xff\xd8')
                        if start < 0:
                            break
                        end = pipe_buf.find(b'\xff\xd9', start + 2)
                        if end < 0:
                            break
                        if new_jpeg is not None:
                            skipped += 1
                        new_jpeg = bytes(pipe_buf[start:end + 2])
                        del pipe_buf[:end + 2]

                    if new_jpeg is not None:
                        frames_dropped += skipped
                        # If we're not in the middle of sending a frame,
                        # replace the latest; otherwise queue it for next send.
                        if not pending_payload:
                            latest_jpeg = new_jpeg
                        else:
                            # A newer frame arrived while we're sending the old one.
                            # Keep the newer one for next send cycle.
                            latest_jpeg = new_jpeg

                # ── 2. Push pending payload to TCP ───────────────────────
                if sock in ready_w and pending_payload:
                    try:
                        n = sock.send(memoryview(pending_payload)[pending_offset:])
                        if n > 0:
                            pending_offset += n
                    except BlockingIOError:
                        pass
                    except (BrokenPipeError, ConnectionResetError):
                        print("\n[live-camera] Connection lost")
                        stop = True
                        break

                    if pending_offset >= len(pending_payload):
                        # Frame fully sent
                        frames_sent += 1
                        total_bytes += len(pending_payload) - 4  # minus header
                        pending_payload = b''
                        pending_offset = 0
                        elapsed = time.monotonic() - t0
                        actual_fps = frames_sent / elapsed if elapsed > 0 else 0
                        avg_kb = (total_bytes / frames_sent / 1024) if frames_sent else 0
                        total = frames_sent + frames_dropped
                        drop_pct = (frames_dropped * 100 // total) if total else 0
                        print(f"\r[live-camera] frames={frames_sent} "
                              f"fps={actual_fps:.1f} "
                              f"~{avg_kb:.1f}KB/frame "
                              f"skip={drop_pct}% "
                              f"elapsed={elapsed:.1f}s",
                              end="", flush=True)

                # ── 3. Start sending a new frame when idle ───────────────
                if not pending_payload and latest_jpeg is not None:
                    if not use_udp:
                        pending_payload = struct.pack('<I', len(latest_jpeg)) + latest_jpeg
                        pending_offset = 0
                        latest_jpeg = None
                    else:
                        seq, udp_drop = send_udp_jpeg_frame(
                            sock, args.host, args.udp_port,
                            seq, w, h, latest_jpeg,
                        )
                        frames_dropped += udp_drop
                        frames_sent += 1
                        total_bytes += len(latest_jpeg)
                        latest_jpeg = None
                        elapsed = time.monotonic() - t0
                        actual_fps = frames_sent / elapsed if elapsed > 0 else 0
                        avg_kb = (total_bytes / frames_sent / 1024) if frames_sent else 0
                        total = frames_sent + frames_dropped
                        drop_pct = (frames_dropped * 100 // total) if total else 0
                        print(f"\r[live-camera] frames={frames_sent} "
                              f"fps={actual_fps:.1f} "
                              f"~{avg_kb:.1f}KB/frame "
                              f"skip={drop_pct}% "
                              f"elapsed={elapsed:.1f}s",
                              end="", flush=True)

        else:
            # Raw RGB mode (legacy)
            while not stop:
                raw = ffmpeg_proc.stdout.read(frame_bytes)
                if len(raw) < frame_bytes:
                    break

                try:
                    sock.sendall(raw)
                except (BrokenPipeError, ConnectionResetError):
                    print("\n[live-camera] Connection lost")
                    break

                frames_sent += 1
                total_bytes += len(raw)
                elapsed = time.monotonic() - t0
                actual_fps = frames_sent / elapsed if elapsed > 0 else 0
                print(f"\r[live-camera] frames={frames_sent} "
                      f"fps={actual_fps:.1f} "
                      f"elapsed={elapsed:.1f}s",
                      end="", flush=True)

    finally:
        sock.close()
        ffmpeg_proc.terminate()
        try:
            ffmpeg_proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            ffmpeg_proc.kill()

    elapsed = time.monotonic() - t0
    # If no frames were sent, surface ffmpeg stderr to help debug
    if frames_sent == 0:
        stderr_out = ffmpeg_proc.stderr.read().decode(errors="replace").strip()
        print(f"\n[live-camera] Done: 0 frames in {elapsed:.1f}s (0.0 fps)")
        if stderr_out:
            print(f"[live-camera] ffmpeg error output:")
            for line in stderr_out.splitlines():
                print(f"[live-camera]   {line}")
        print(f"[live-camera] Hint: check camera permissions, device index, ")
        print(f"[live-camera]       or capture size (try without --capture-size)")
        return 1
    elif elapsed > 0:
        print(f"\n[live-camera] Done: {frames_sent} frames in {elapsed:.1f}s "
              f"({frames_sent / elapsed:.1f} fps)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
