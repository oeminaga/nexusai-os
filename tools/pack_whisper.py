#!/usr/bin/env python3
"""Pack a Hugging Face Whisper checkpoint into a `.nxstt` speech-to-text pack
(2026-12-01). Format: src/kernel/stt_pack_header.rs (the normative layout).

  python3 tools/pack_whisper.py --model .state/whisper-tiny-en \
      --out .state/whisper-tiny-en.nxstt
  python3 tools/pack_whisper.py --synthetic --out tests/fixtures/stt/synthetic.nxstt

Weights are stored f16; `mel_filters` (the WhisperFeatureExtractor filter
bank, 80 x 201) is stored f32. Needs numpy + safetensors (the `--model` path
also reads preprocessor_config.json and uses transformers only to compute the
filter bank the reference uses).
"""
import argparse
import json
import pathlib
import struct

import numpy as np

MAGIC = b"NXSTTPK1"
HEADER = 52
ENTRY = 40
ALIGN = 64
F16, F32 = 0, 1


def fnv1a32(s: bytes) -> int:
    h = 0x811C9DC5
    for b in s:
        h ^= b
        h = (h * 0x01000193) & 0xFFFFFFFF
    return h


def write_pack(out, cfg, tensors, vocab):
    """tensors: list of (name, np.ndarray, dtype); vocab: list[str] by id."""
    names = [t[0] for t in tensors]
    hashes = [fnv1a32(n.encode()) for n in names]
    assert len(set(hashes)) == len(hashes), "fnv1a collision in tensor names"
    dir_off = HEADER
    vocab_blob = b"".join(struct.pack("<H", len(v.encode())) + v.encode() for v in vocab)
    vocab_off = dir_off + ENTRY * len(tensors)
    data_off = (vocab_off + len(vocab_blob) + ALIGN - 1) // ALIGN * ALIGN
    entries, chunks, pos = [], [], 0
    for (name, arr, dt), h in zip(tensors, hashes):
        a = np.ascontiguousarray(arr, dtype="<f2" if dt == F16 else "<f4")
        raw = a.tobytes()
        assert 1 <= a.ndim <= 4, name
        dims = list(a.shape) + [0] * (4 - a.ndim)
        entries.append(struct.pack("<IBBxx4IQQ", h, a.ndim, dt, *dims, pos, len(raw)))
        pad = (-len(raw)) % ALIGN
        chunks.append(raw + b"\0" * pad)
        pos += len(raw) + pad
    hdr = MAGIC + struct.pack(
        "<11I", cfg["n_mels"], cfg["d_model"], cfg["n_enc"], cfg["n_dec"], cfg["n_heads"],
        len(vocab), len(tensors), dir_off, data_off, vocab_off, len(vocab_blob))
    assert len(hdr) == HEADER
    body = hdr + b"".join(entries) + vocab_blob
    body += b"\0" * (data_off - len(body))
    pathlib.Path(out).write_bytes(body + b"".join(chunks))


def from_hf(model_dir: pathlib.Path):
    from safetensors import safe_open
    from transformers import WhisperFeatureExtractor

    c = json.loads((model_dir / "config.json").read_text())
    # The kernel engine supports the English-only family only (stt_infer::
    # geometry_ok): 80 mels and the 51864-token .en vocabulary.
    if c["num_mel_bins"] != 80 or c["vocab_size"] != 51864:
        raise SystemExit(f"pack_whisper: {model_dir} is not an English-only (.en) Whisper "
                         f"checkpoint (mels={c['num_mel_bins']}, vocab={c['vocab_size']})")
    cfg = dict(n_mels=c["num_mel_bins"], d_model=c["d_model"], n_enc=c["encoder_layers"],
               n_dec=c["decoder_layers"], n_heads=c["encoder_attention_heads"])
    fe = WhisperFeatureExtractor.from_pretrained(model_dir)
    tensors = [("mel_filters", fe.mel_filters.T.astype(np.float32), F32)]
    with safe_open(model_dir / "model.safetensors", "np") as f:
        for k in sorted(f.keys()):
            if k == "proj_out.weight":  # tied to decoder.embed_tokens
                continue
            name = k[len("model."):] if k.startswith("model.") else k
            tensors.append((name, f.get_tensor(k), F16))
    vocab_map = json.loads((model_dir / "vocab.json").read_text())
    added = json.loads((model_dir / "added_tokens.json").read_text())
    vocab_map.update(added)
    n = c["vocab_size"]
    by_id = [""] * n
    for tok, i in vocab_map.items():
        if i < n:
            by_id[i] = tok
    assert all(by_id), "vocab has holes"
    return cfg, tensors, by_id


def synthetic():
    rng = np.random.default_rng(1)
    cfg = dict(n_mels=4, d_model=8, n_enc=1, n_dec=1, n_heads=2)
    tensors = [
        ("mel_filters", rng.standard_normal((4, 201)).astype(np.float32), F32),
        ("encoder.conv1.weight", rng.standard_normal((8, 4, 3)), F16),
        ("decoder.embed_tokens.weight", np.arange(24, dtype=np.float32).reshape(3, 8), F16),
    ]
    return cfg, tensors, ["!", "Ġhi", "<|endoftext|>"]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--model", type=pathlib.Path)
    ap.add_argument("--synthetic", action="store_true")
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    cfg, tensors, vocab = synthetic() if a.synthetic else from_hf(a.model)
    write_pack(a.out, cfg, tensors, vocab)
    print(f"{a.out}: {len(tensors)} tensors, vocab {len(vocab)}, "
          f"{pathlib.Path(a.out).stat().st_size / 2**20:.1f} MiB")


if __name__ == "__main__":
    main()
