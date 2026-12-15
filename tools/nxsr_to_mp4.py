#!/usr/bin/env python3
"""Convert a NexusAI `rec screen` recording (NXSR0001, 2026-11-30) to MP4.

The device stores timestamped PNG frames (no video encoder on board); this
splits them out and lets ffmpeg's concat demuxer keep each frame's real
duration.  `--frames-dir DIR` only writes the PNGs (no ffmpeg needed).

Usage: nxsr_to_mp4.py IN.nxsr OUT.mp4
       nxsr_to_mp4.py IN.nxsr --verify   (source recordings: frame sha256)
       nxsr_to_mp4.py IN.nxsr --frames-dir DIR
"""
import argparse
import os
import shutil
import struct
import subprocess
import sys
import tempfile


def read_frames(data):
    if len(data) < 20 or data[:8] != b"NXSR0001":
        raise ValueError("not an NXSR0001 file")
    w, h, fps, flags = struct.unpack("<IIHH", data[8:20])
    frames, i = [], 20
    while i + 8 <= len(data):
        t, n = struct.unpack("<II", data[i:i + 8])
        if i + 8 + n > len(data):
            break  # truncated tail: keep the complete frames
        frames.append((t, data[i + 8:i + 8 + n]))
        i += 8 + n
    return (w, h, fps, flags), frames


def png_text_and_pixels(png):
    """tEXt chunks and raw RGB888 pixels of an 8-bit RGB PNG (filters 0-4)."""
    import zlib
    i, text, idat, w = 8, {}, b"", 0
    while i + 8 <= len(png):
        n, ty = struct.unpack(">I4s", png[i:i + 8])
        d = png[i + 8:i + 8 + n]
        if ty == b"IHDR":
            w, h = struct.unpack(">II", d[:8])
        elif ty == b"tEXt":
            k, _, v = d.partition(b"\0")
            text[k.decode("latin-1")] = v.decode("latin-1")
        elif ty == b"IDAT":
            idat += d
        i += 12 + n
    raw, stride, out, prev = zlib.decompress(idat), w * 3, bytearray(), bytearray(w * 3)
    for y in range(h):
        f, row = raw[y * (stride + 1)], bytearray(raw[y * (stride + 1) + 1:(y + 1) * (stride + 1)])
        for x in range(stride):
            a = row[x - 3] if x >= 3 else 0
            b, c = prev[x], (prev[x - 3] if x >= 3 else 0)
            if f == 1:
                row[x] = (row[x] + a) & 255
            elif f == 2:
                row[x] = (row[x] + b) & 255
            elif f == 3:
                row[x] = (row[x] + (a + b) // 2) & 255
            elif f == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                row[x] = (row[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 255
        out += row
        prev = row
    return text, bytes(out)


def verify_source(frames, sidecar=None):
    """Check every frame's SourceSHA256 against its decoded pixels, the
    SourceChain links (screen_rec_fmt.rs chain_next) and, when given, the
    .chain sidecar's frame count and last link."""
    import hashlib
    bad, backends = 0, set()
    chain = hashlib.sha256(b"NXSR-SOURCE-CHAIN-1").digest()
    for k, (t_ms, png) in enumerate(frames):
        text, px = png_text_and_pixels(png)
        digest = hashlib.sha256(px).digest()
        want = text.get("SourceSHA256")
        if want is None or digest.hex() != want:
            bad += 1
            print(f"frame {k}: sha256 MISMATCH (seq {text.get('SourceSeq')})")
        seq = int(text.get("SourceSeq", "0"))
        chain = hashlib.sha256(chain + struct.pack("<QI", seq, t_ms) + digest).digest()
        if text.get("SourceChain") != chain.hex():
            bad += 1
            print(f"frame {k}: chain link MISMATCH (dropped, reordered or edited frame)")
        backends.add(text.get("SourceBackend", "?"))
    print(f"verify: {len(frames) - bad}/{len(frames)} frames match their SourceSHA256"
          f" (capture: {', '.join(sorted(backends))})")
    if sidecar is not None:
        lines = dict(l.split(" ", 1) for l in sidecar.decode().splitlines()[1:] if " " in l)
        if int(lines.get("frames", "-1")) != len(frames) or lines.get("head") != chain.hex():
            bad += 1
            print(f"chain sidecar MISMATCH: says {lines.get('frames')} frames, file has {len(frames)}")
        else:
            print("verify: chain sidecar matches (no frame missing at the end)")
    else:
        print("verify: no .chain sidecar given; a cut-off tail would not show")
    return bad == 0


def verify_sig(chain_bytes, sig_text, pin=None):
    """Check the `.sig` sidecar (2026-12-10): hybrid Ed25519 + ML-DSA-65 over
    b"NXSR-SOURCE-SIG-1\\n" + the .chain bytes; both halves must verify.
    The key in the file proves nothing alone: pass --key-id with the id the
    device printed/audited (`rec source key`) to tie it to the device."""
    import hashlib as _h
    import subprocess as _sp
    import tempfile as _tf
    f = dict(l.split(" ", 1) for l in sig_text.decode().splitlines()[1:] if " " in l)
    ed_pk, pq_pk, sig = (bytes.fromhex(f[k]) for k in ("ed25519", "mldsa65", "sig"))
    kid = _h.sha256(ed_pk + pq_pk).digest()[:16].hex()
    if kid != f.get("keyid"):
        print("signature: key id in the file does not match its keys")
        return False
    msg = b"NXSR-SOURCE-SIG-1\n" + chain_bytes
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
    try:
        Ed25519PublicKey.from_public_bytes(ed_pk).verify(sig[:64], msg)
    except Exception:
        print("signature: Ed25519 half INVALID")
        return False
    spki = bytes.fromhex("308207b2300b0609608648016503040312038207a100") + pq_pk
    with _tf.TemporaryDirectory() as td:
        for n, b in (("pk.der", spki), ("msg.bin", msg), ("sig.bin", sig[64:])):
            with open(os.path.join(td, n), "wb") as o:
                o.write(b)
        r = _sp.run(["openssl", "pkeyutl", "-verify", "-pubin", "-keyform", "DER",
                     "-inkey", os.path.join(td, "pk.der"), "-rawin",
                     "-in", os.path.join(td, "msg.bin"),
                     "-sigfile", os.path.join(td, "sig.bin")], capture_output=True)
    if r.returncode != 0:
        print("signature: ML-DSA-65 half INVALID (needs OpenSSL >= 3.5)")
        return False
    print(f"verify: signature valid, key {kid} ({f.get('root')} root)")
    if pin is None:
        print("verify: key not pinned (--key-id); anyone can sign with a key of their own")
        return True
    if pin.lower() != kid:
        print(f"signature: key {kid} is NOT the pinned key {pin}")
        return False
    print("verify: key matches the pinned device key")
    return True


def write_frames(frames, d):
    os.makedirs(d, exist_ok=True)
    paths = []
    for k, (_, png) in enumerate(frames):
        p = os.path.join(d, f"frame-{k:05d}.png")
        with open(p, "wb") as f:
            f.write(png)
        paths.append(p)
    return paths


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("input")
    ap.add_argument("output", nargs="?")
    ap.add_argument("--frames-dir")
    ap.add_argument("--verify", action="store_true",
                    help="source recording: check each frame's SourceSHA256")
    ap.add_argument("--key-id", help="with --verify: the device's recording key id to pin")
    a = ap.parse_args()
    with open(a.input, "rb") as f:
        (w, h, fps, flags), frames = read_frames(f.read())
    print(f"{len(frames)} frames {w}x{h} nominal {fps} fps")
    if flags & 1:
        # FLAG_COMPOSITE (screen_rec_fmt.rs): the screen with its GUI and
        # overlays, never a source recording of a camera or endoscope.
        print("screen composite: GUI and overlays are drawn over any source image")
    if flags & 2:
        # FLAG_SOURCE: camera frames exactly as captured; detector boxes
        # are in IN.nxsr.overlay, never in the frames.  Each frame PNG
        # carries SourceSHA256 of its raw RGB pixels.
        print("source recording: camera frames as captured, no overlays")
    if not frames:
        sys.exit("no frames")
    if a.verify:
        side = None
        if os.path.exists(a.input + ".chain"):
            with open(a.input + ".chain", "rb") as f:
                side = f.read()
        ok = verify_source(frames, side)
        if os.path.exists(a.input + ".sig") and side is not None:
            with open(a.input + ".sig", "rb") as f:
                ok = verify_sig(side, f.read(), a.key_id) and ok
        else:
            print("verify: no .sig sidecar; who made the file is not shown")
            ok = ok and a.key_id is None
        sys.exit(0 if ok else 1)
    if a.frames_dir:
        write_frames(frames, a.frames_dir)
        return
    if not a.output:
        sys.exit("give OUT.mp4 or --frames-dir")
    if not shutil.which("ffmpeg"):
        sys.exit("ffmpeg not found (use --frames-dir)")
    with tempfile.TemporaryDirectory() as d:
        paths = write_frames(frames, d)
        lst = os.path.join(d, "list.txt")
        with open(lst, "w") as f:
            for k, p in enumerate(paths):
                nxt = frames[k + 1][0] if k + 1 < len(frames) else frames[k][0] + 1000 // max(fps, 1)
                f.write(f"file '{p}'\nduration {max(nxt - frames[k][0], 1) / 1000:.3f}\n")
            f.write(f"file '{paths[-1]}'\n")
        subprocess.run(["ffmpeg", "-y", "-loglevel", "error", "-f", "concat", "-safe", "0",
                        "-i", lst, "-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2", "-pix_fmt", "yuv420p",
                        "-vsync", "vfr", a.output], check=True)
    print(f"wrote {a.output}")


if __name__ == "__main__":
    main()
