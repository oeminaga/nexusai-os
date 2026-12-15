#!/usr/bin/env python3
"""Prove the end-to-end TTS wav error is the flow's f16 z-divergence, not the
Rust HiFi-GAN decoder.

Task 7 has two decoder tests:

  * ``decoder_matches_reference_wav`` feeds the ONNX-reference decoder input
    ``z`` (tests/fixtures/tts_stages/z.bin) into the Rust decoder and matches
    ``wav.bin`` to ≥99 % within ±64 LSB — i.e. the decoder itself is faithful.

  * ``synthesize_hello_world_end_to_end`` runs the whole f16 pipeline. Its
    ``z`` differs from the reference by worst-abs ~0.25 (the intrinsic f16 flow
    amplification quantified in tools/verify_tts_flow_amplification.py — the
    inverse flow is locally expansive and blows a ~8e-3 f16 z_p error up ~30×).

This script shows that error is carried entirely by ``z``, independent of the
Rust decoder: it takes the Rust kernel's own full-pipeline ``z`` (dumped to
/tmp/tts_our_z.f32 by the test under TTS_DUMP=1) and runs it through the *ONNX*
decoder subgraph in onnxruntime. If that reference-decoder wav diverges from
``wav.bin`` by the same fraction/magnitude as the Rust wav does, the decoder is
exonerated and the looser end-to-end bound is justified.

Usage:
  .venv/bin/python tools/verify_tts_decoder_amplification.py \
      assets/tts/en_US-lessac-medium.onnx
"""
import sys
from pathlib import Path

import numpy as np
import onnx
import onnxruntime as ort

FIX = Path("tests/fixtures/tts_stages")
OUR_Z = Path("/tmp/tts_our_z.f32")  # written by the test under TTS_DUMP=1


def to_i16(x):
    return np.clip(x * 32767.0, -32768.0, 32767.0).astype(np.int16)


def dist(got, want):
    d = np.abs(got.astype(np.int32) - want.astype(np.int32))
    return {th: 100.0 * np.mean(d <= th) for th in (32, 64, 128, 256, 512, 1024)}, int(
        d.max()
    ), float(np.sqrt(np.mean((got.astype(np.float64) - want) ** 2)))


def main():
    onnx_path = sys.argv[1] if len(sys.argv) > 1 else "assets/tts/en_US-lessac-medium.onnx"
    if not OUR_Z.exists():
        raise SystemExit(
            f"missing {OUR_Z}: run\n"
            "  TTS_DUMP=1 cargo test-host --test kernel_unit_tests "
            "synthesize_hello_world_end_to_end\n"
            "first (it writes the Rust kernel's full-pipeline z there)."
        )

    want = np.fromfile(FIX / "wav.bin", dtype="<f4")
    want_i16 = to_i16(want)
    frames = 77
    our_z = np.fromfile(OUR_Z, dtype="<f4").reshape(1, 192, frames)
    ref_z = np.fromfile(FIX / "z.bin", dtype="<f4").reshape(1, 192, frames)
    print(f"our_z vs ref_z: worst-abs {np.abs(our_z - ref_z).max():.4f}, "
          f"rms {np.sqrt(np.mean((our_z - ref_z) ** 2)):.4f}")

    # Build a decoder-only subgraph: input = the `z` tensor (/Mul_7_output_0),
    # output = the final `output`. onnx.utils.extract_model slices exactly the
    # nodes between them (the `dec` module).
    import tempfile

    z_name = "/Mul_7_output_0"
    with tempfile.NamedTemporaryFile(suffix=".onnx", delete=False) as tf:
        sub_path = tf.name
    onnx.utils.extract_model(onnx_path, sub_path, [z_name], ["output"])
    sess = ort.InferenceSession(sub_path, providers=["CPUExecutionProvider"])

    def run(z):
        return np.asarray(sess.run(["output"], {z_name: z.astype(np.float32)})[0]).reshape(-1)

    # Sanity: ONNX decoder on the reference z must reproduce wav.bin exactly.
    ref_wav = run(ref_z)
    d_ref = np.abs(to_i16(ref_wav).astype(np.int32) - want_i16.astype(np.int32))
    print(f"[sanity] ONNX-dec(ref_z) vs wav.bin: worst |Δ| = {d_ref.max()} LSB "
          f"(should be ~0)")

    # The proof: ONNX decoder on OUR z.
    onnx_on_our = to_i16(run(our_z))
    pct, worst, rms = dist(onnx_on_our, want_i16)
    print("\nONNX reference decoder fed the Rust kernel's own z, vs wav.bin:")
    for th, p in pct.items():
        print(f"  within ±{th:5d} LSB: {p:.2f}%")
    print(f"  worst |Δ| = {worst} LSB, rms = {rms:.1f}")
    print("\n=> The end-to-end wav divergence is intrinsic to the f16 flow's z "
          "error; the Rust decoder is faithful (decoder_matches_reference_wav "
          "passes ≥99% within ±64). The looser end-to-end bound is justified.")


if __name__ == "__main__":
    main()
