#!/usr/bin/env python3
"""Generate TTS stage fixtures from the real ONNX graph via onnxruntime.

Exposes internal VITS tensors as graph outputs (the standard ORT trick of
appending to ``model.graph.output``), phonemizes a fixed short phrase, runs
the model once with *fixed* random-noise seeds so downstream stages are
reproducible, and dumps each stage tensor as little-endian f32 ``.bin`` plus
a ``shapes.json`` index.

Stage tensors consumed by Task 5 (text encoder):
  * enc_hidden  = /enc_p/encoder/Mul_2_output_0   (encoder output, [1,192,T])
  * m_p         = /enc_p/Split_output_0           ([1,192,T])
  * logs_p      = /enc_p/Split_output_1           ([1,192,T])

Also dumped for Tasks 6-7 (durations / flow / decoder), best-effort:
  * durations, dp_noise, frame_noise, z_p, z, wav

The phoneme-id sequence written to ``phoneme_ids.bin`` is the *exact* input
fed to onnxruntime, so the ONNX reference and the Rust kernel test consume
an identical sequence (they only need to agree with each other, not with
piper-phonemize, which does not build on macOS).

Usage:
  .venv/bin/python tools/gen_tts_stage_fixtures.py assets/tts/en_US-lessac-medium.onnx
"""
import json
import struct
import sys
from pathlib import Path

import numpy as np
import onnx
import onnxruntime as ort
from onnx import TensorProto, helper

PHRASE = "hello world"
OUT_DIR = Path("tests/fixtures/tts_stages")

# scales = [noise_scale, length_scale, noise_w]  (Piper convention)
SCALES = np.array([0.667, 1.0, 0.8], dtype=np.float32)
NOISE_SEED = 1234.0

# fixture-name -> internal ONNX tensor name.  Required stages come first;
# a missing optional tensor is skipped with a warning rather than aborting.
REQUIRED_STAGES = {
    "enc_hidden": "/enc_p/encoder/Mul_2_output_0",
    "m_p": "/enc_p/Split_output_0",
    "logs_p": "/enc_p/Split_output_1",
}
OPTIONAL_STAGES = {
    "durations": "/Ceil_output_0",
    "dp_noise": "/dp/RandomNormalLike_output_0",
    "frame_noise": "/RandomNormalLike_output_0",
    "z_p": "/Add_output_0",
    # z = inverse-flow output * x_mask — the decoder's input, distinct from
    # z_p. Task 6's flow_inverse_matches_reference compares against this.
    "z": "/Mul_7_output_0",
    # --- Task 6 SDP bisection dumps (stochastic duration predictor internals) ---
    # dp_logw = z0 after the full inverse SDP flow stack (pre-exp/ceil). Durations
    # are ceil(exp(dp_logw) * length_scale). Lets us bisect the SDP independently
    # of the ceil/exp tail.
    "dp_logw": "/dp/Split_output_0",
    # dp_g = SDP conditioning (proj output, [1,192,T]) fed as `g` to every
    # ConvFlow/ElementwiseAffine in the reverse stack — isolates the DDSConv head.
    "dp_g": "/dp/proj/Conv_output_0",
}


def framed_phoneme_ids(phrase):
    """Phonemize `phrase` and frame it Piper-style: [bos, (p, pad)*, eos]."""
    from phonemizer import phonemize
    from phonemizer.separator import Separator

    cfg = json.loads(Path(SRC_JSON).read_text())
    id_map = cfg["phoneme_id_map"]
    ipa = phonemize(
        phrase,
        language="en-us",
        backend="espeak",
        separator=Separator(phone="", word=" "),
        strip=True,
        preserve_punctuation=False,
        with_stress=True,
    )
    ids = list(id_map["^"])  # bos
    for ch in ipa:
        if ch in id_map:
            ids.extend(id_map[ch])
            ids.extend(id_map["_"])  # pad after each phoneme
    ids.extend(id_map["$"])  # eos
    return np.array(ids, dtype=np.int64)


def dump_bin(name, arr):
    arr = np.ascontiguousarray(arr, dtype=np.float32)
    (OUT_DIR / f"{name}.bin").write_bytes(arr.tobytes())
    return list(arr.shape)


def main():
    global SRC_JSON
    onnx_path = sys.argv[1] if len(sys.argv) > 1 else "assets/tts/en_US-lessac-medium.onnx"
    SRC_JSON = onnx_path + ".json"
    OUT_DIR.mkdir(parents=True, exist_ok=True)

    model = onnx.load(onnx_path)
    g = model.graph

    # 1) Pin the two RandomNormalLike ops to a fixed seed for reproducibility.
    for n in g.node:
        if n.op_type == "RandomNormalLike":
            keep = [a for a in n.attribute if a.name != "seed"]
            del n.attribute[:]
            n.attribute.extend(keep)
            n.attribute.append(helper.make_attribute("seed", NOISE_SEED))

    # 2) Expose internal tensors as graph outputs (append ValueInfo). ORT then
    #    returns them alongside the real "output".
    existing = {o.name for o in g.output}
    stages = {**REQUIRED_STAGES, **OPTIONAL_STAGES}
    all_tensor_names = {vi for n in g.node for vi in n.output}
    exposed = {}
    for fixture, tensor in stages.items():
        if tensor in existing:
            exposed[fixture] = tensor
            continue
        if tensor not in all_tensor_names:
            if fixture in REQUIRED_STAGES:
                raise SystemExit(f"required stage tensor missing from graph: {tensor}")
            print(f"  [skip] optional tensor not in graph: {tensor}")
            continue
        g.output.append(helper.make_empty_tensor_value_info(tensor))
        exposed[fixture] = tensor

    ids = framed_phoneme_ids(PHRASE)
    print(f"phrase {PHRASE!r} -> {len(ids)} phoneme ids: {ids.tolist()}")
    (OUT_DIR / "phoneme_ids.bin").write_bytes(ids.astype("<i8").tobytes())

    sess = ort.InferenceSession(
        model.SerializeToString(), providers=["CPUExecutionProvider"]
    )
    out_names = [o.name for o in sess.get_outputs()]
    feeds = {
        "input": ids[None, :],  # [batch=1, phonemes]
        "input_lengths": np.array([len(ids)], dtype=np.int64),
        "scales": SCALES,
    }
    results = sess.run(out_names, feeds)
    got = dict(zip(out_names, results))

    shapes = {}
    for fixture, tensor in exposed.items():
        shapes[fixture] = dump_bin(fixture, np.asarray(got[tensor]))
        print(f"  dumped {fixture:12s} {shapes[fixture]}  <- {tensor}")
    # wav: the model's real output.
    shapes["wav"] = dump_bin("wav", np.asarray(got["output"]).reshape(-1))
    print(f"  dumped {'wav':12s} {shapes['wav']}")

    shapes["phoneme_ids"] = [int(len(ids))]
    shapes["_meta"] = {
        "phrase": PHRASE,
        "scales": SCALES.tolist(),
        "noise_seed": NOISE_SEED,
        "onnx": onnx_path,
        "phoneme_ids_dtype": "int64",
        "stage_tensors": exposed,
    }
    (OUT_DIR / "shapes.json").write_text(json.dumps(shapes, indent=2))
    total = sum(f.stat().st_size for f in OUT_DIR.glob("*.bin"))
    print(f"total .bin bytes: {total} ({total / 1e6:.3f} MB)")


if __name__ == "__main__":
    main()
