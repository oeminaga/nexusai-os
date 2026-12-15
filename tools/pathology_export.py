#!/usr/bin/env python3
"""Export a digital-pathology foundation model to ONNX for NXGraph.

Host-side only (run with the optional environment: `make pathology-env`, then
`.venv-ml/bin/python3 tools/pathology_export.py <name>`).  Nothing here runs
on, or ships with, a NexusAI OS device.

What it does, for one entry of tools/pathology_models.json:

  1. Loads the model with the loader its authors document (timm or
     transformers) under YOUR Hugging Face access — gated models need
     `huggingface-cli login` and accepted terms on the model page.  No
     weights are bundled with this repository and none are written into it:
     output goes to .state/pathology/<name>/ (git-ignored).
  2. Wraps it so the exported graph's output IS the tile embedding (class
     token, or class token + mean patch token) — the device needs no
     post-processing.
  3. Exports ONNX at a fixed 1x3xHxW, then constant-folds it with
     onnxruntime's BASIC optimisation level (semantics-preserving: folds the
     Shape/Expand/ConstantOfShape chains exporters leave behind; introduces
     no vendor ops).
  4. Writes inputs/<stem>.f32le (preprocessed tiles, or ONE seeded noise
     tensor `noise0` when no tiles are given) and float/<stem>.f32le (the
     float embeddings from onnxruntime — the reference the quantized kernel
     output is compared with by tools/nxgraph_quant_report.py).

`--random-init` builds the same ARCHITECTURE with random weights (no
download, no licence): it proves compile / memory / timing for that shape,
and says nothing about quantization quality.

Licences: read `use_terms` in tools/pathology_models.json before using a
model for anything beyond a local research measurement.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import sys

import numpy as np

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent
REGISTRY = REPO_ROOT / "tools" / "pathology_models.json"


def die(msg: str) -> "NoReturn":  # noqa: F821
    print(f"error: {msg}", file=sys.stderr)
    raise SystemExit(1)


def load_entry(name: str) -> dict:
    models = json.loads(REGISTRY.read_text())["models"]
    for m in models:
        if m["name"] == name:
            return m
    die(f"unknown model '{name}'. Known: "
        + ", ".join(m["name"] for m in models))


def _resolve_kwargs(kwargs: dict) -> dict:
    """Loader kwargs are data; layer classes are named as strings."""
    import timm
    import torch
    table = {
        "timm.layers.SwiGLUPacked": timm.layers.SwiGLUPacked,
        "torch.nn.SiLU": torch.nn.SiLU,
    }
    return {k: table.get(v, v) if isinstance(v, str) else v
            for k, v in kwargs.items()}


def build_model(entry: dict, random_init: bool):
    """Returns (torch module mapping x -> embedding, mean, std, note)."""
    import torch
    loader = entry.get("loader")
    if not loader:
        die(f"{entry['name']}: no machine loader in the registry (see "
            f"'load': {entry.get('load')!r}); this model needs a custom "
            f"export and is not supported by this tool yet")
    if loader["kind"] == "gigatime_flash":
        return _build_gigatime_flash(entry, loader, random_init)
    embedding = entry.get("embedding")
    note = ""
    if embedding not in ("cls", "cls+mean_patch"):
        note = (f"registry embedding rule is {embedding!r}; exporting the "
                f"class token")
        embedding = "cls"

    if loader["kind"] == "timm":
        import timm
        # Explicit matmul/softmax attention instead of the fused
        # scaled_dot_product_attention op: same maths, plain ONNX.
        timm.layers.set_fused_attn(False)
        kwargs = _resolve_kwargs(loader.get("kwargs", {}))
        kwargs["dynamic_img_size"] = False  # static shapes for the device
        if random_init:
            twin = loader.get("random_init_twin")
            if not twin:
                die(f"{entry['name']}: no 'random_init_twin' in the registry")
            print(f"twin    {twin['arch']}  (config source: {twin['source']})")
            kwargs = _resolve_kwargs(twin.get("kwargs", {}))
            kwargs["dynamic_img_size"] = False
            model = timm.create_model(twin["arch"], pretrained=False,
                                      **kwargs)
            # LayerScale initialises to init_values (1e-5): with untrained
            # weights every residual branch would be scaled to nothing, the
            # output would be the class token through the final norm, and
            # int8-vs-float agreement would be a meaningless 1.00000
            # (observed 2026-11-15).  Open the branches so quantization
            # error actually propagates through all blocks.
            n_ls = 0
            with torch.no_grad():
                for pname, param in model.named_parameters():
                    if pname.endswith(".gamma"):
                        param.fill_(1.0)
                        n_ls += 1
            if n_ls:
                note += (("; " if note else "")
                         + f"random-init: {n_ls} LayerScale gammas set to "
                           f"1.0 so residual branches contribute")
        elif loader.get("arch"):
            # The repository's config.json names an architecture plain timm
            # does not register (GigaPath-Flash: `gigapath_tile_enc_dinov2s`,
            # registered only by the authors' `gigapath` package).  Build the
            # same VisionTransformer from the registry's args — copied from
            # the authors' code, see the entry's `loader.source` — and load
            # the checkpoint strictly, so any mismatch fails loud.
            from huggingface_hub import hf_hub_download
            model = timm.create_model(loader["arch"], pretrained=False,
                                      **kwargs)
            path = hf_hub_download(loader["id"], loader["weights_file"])
            state = torch.load(path, map_location="cpu", weights_only=True)  # nosemgrep: trailofbits.python.pickles-in-pytorch.pickles-in-pytorch -- weights_only=True refuses pickled code
            if isinstance(state, dict) and "model" in state \
                    and isinstance(state["model"], dict):
                state = state["model"]
            model.load_state_dict(state, strict=True)
            print(f"weights {loader['id']}/{loader['weights_file']} "
                  f"({len(state)} tensors, strict load)")
        else:
            model = timm.create_model(loader["id"], pretrained=True, **kwargs)
        model.eval()
        cfg = getattr(model, "pretrained_cfg", {}) or {}
        mean = entry.get("mean") or list(cfg.get("mean", (0.485, 0.456, 0.406)))
        std = entry.get("std") or list(cfg.get("std", (0.229, 0.224, 0.225)))
        prefix = int(getattr(model, "num_prefix_tokens", 1))

        class Wrap(torch.nn.Module):
            def __init__(self):
                super().__init__()
                self.m = model

            def forward(self, x):
                tokens = self.m.forward_features(x)
                cls = tokens[:, 0]
                if embedding == "cls":
                    return cls
                patch = tokens[:, prefix:].mean(dim=1)
                return torch.cat([cls, patch], dim=-1)

        return Wrap().eval(), mean, std, note

    if loader["kind"] == "transformers":
        from transformers import AutoConfig, AutoModel
        trust = bool(loader.get("trust_remote_code", False))
        if trust and not loader.get("remote_code_reviewed"):
            die(f"{entry['name']} loads through repository-supplied Python "
                f"(trust_remote_code).  Read that code first, then set "
                f"\"remote_code_reviewed\": true in the registry entry's "
                f"loader.")
        if random_init:
            config = AutoConfig.from_pretrained(loader["id"],
                                                trust_remote_code=trust)
            model = AutoModel.from_config(config, trust_remote_code=trust)
        else:
            model = AutoModel.from_pretrained(loader["id"],
                                              trust_remote_code=trust)
        model.eval()
        mean = entry.get("mean") or [0.485, 0.456, 0.406]
        std = entry.get("std") or [0.229, 0.224, 0.225]
        if not entry.get("mean"):
            try:
                from transformers import AutoImageProcessor
                proc = AutoImageProcessor.from_pretrained(
                    loader["id"], trust_remote_code=trust)
                mean, std = list(proc.image_mean), list(proc.image_std)
            except Exception as e:  # noqa: BLE001 - optional metadata
                note += f" (image processor unavailable: {e}; ImageNet stats)"

        class Wrap(torch.nn.Module):
            def __init__(self):
                super().__init__()
                self.m = model

            def forward(self, x):
                tokens = self.m(pixel_values=x).last_hidden_state
                cls = tokens[:, 0]
                if embedding == "cls":
                    return cls
                return torch.cat([cls, tokens[:, 1:].mean(dim=1)], dim=-1)

        return Wrap().eval(), mean, std, note

    die(f"{entry['name']}: unknown loader kind {loader['kind']!r}")


def _gigatime_state(loader: dict):
    import torch
    from huggingface_hub import hf_hub_download
    path = hf_hub_download(loader["id"], loader["weights_file"])
    return torch.load(path, map_location="cpu", weights_only=True)  # nosemgrep: trailofbits.python.pickles-in-pytorch.pickles-in-pytorch -- weights_only=True refuses pickled code


def _build_gigatime_flash(entry: dict, loader: dict, random_init: bool,
                          merge_patch_embed_lora: bool = False):
    """Image-to-image model (H&E tile -> virtual mIF maps); the model
    class lives in tools/pathology_archs.py (adapted from the authors'
    Apache-2.0 notebook).  The exported output is sigmoid(logits) when the
    registry says the authors apply it, i.e. per-channel probabilities."""
    import timm
    import torch
    sys.path.insert(0, str(REPO_ROOT / "tools"))
    import pathology_archs
    timm.layers.set_fused_attn(False)
    if random_init:
        model = pathology_archs.GigaTIMEFlash()
        model.resize_pos_embed()
        model.eval()
        note = "random-init GigaTIME-Flash"
    else:
        model, info = pathology_archs.load_gigatime_flash(
            _gigatime_state(loader),
            merge_patch_embed_lora=merge_patch_embed_lora)
        note = (f"{info['tensors_loaded']} tensors loaded strictly; "
                f"{info['lora_merged']} LoRA adapters merged into the base "
                f"weights; ignored as in the authors' notebook: "
                f"{info['lora_ignored'] or 'none'}")
    sigmoid = bool(loader.get("apply_sigmoid", False))

    class Wrap(torch.nn.Module):
        def __init__(self):
            super().__init__()
            self.m = model

        def forward(self, x):
            y = self.m(x)
            return torch.sigmoid(y) if sigmoid else y

    mean = entry.get("mean") or [0.485, 0.456, 0.406]
    std = entry.get("std") or [0.229, 0.224, 0.225]
    return Wrap().eval(), mean, std, note


def preprocess(path: pathlib.Path, size: int, resize: int, mean, std,
               resample: str = "bicubic"):
    from PIL import Image
    img = Image.open(path).convert("RGB")
    w, h = img.size
    s = resize / min(w, h)
    img = img.resize((max(size, round(w * s)), max(size, round(h * s))),
                     {"bicubic": Image.BICUBIC,
                      "bilinear": Image.BILINEAR}[resample])
    w, h = img.size
    left, top = (w - size) // 2, (h - size) // 2
    img = img.crop((left, top, left + size, top + size))
    a = np.asarray(img, dtype=np.float32) / 255.0
    a = (a - np.asarray(mean, np.float32)) / np.asarray(std, np.float32)
    return np.ascontiguousarray(a.transpose(2, 0, 1)[None], dtype=np.float32)


def fold_constants(raw: pathlib.Path, out: pathlib.Path) -> None:
    """onnxruntime BASIC optimisation: constant folding + redundant-node
    elimination only (EXTENDED and above introduce com.microsoft ops)."""
    import onnxruntime as ort
    so = ort.SessionOptions()
    so.graph_optimization_level = ort.GraphOptimizationLevel.ORT_ENABLE_BASIC
    so.optimized_model_filepath = str(out)
    # Models over protobuf's 2 GiB limit keep their weights in a side file.
    so.add_session_config_entry(
        "session.optimized_model_external_initializers_file_name",
        out.name + ".data")
    so.add_session_config_entry(
        "session.optimized_model_external_initializers_min_size_in_bytes",
        "1024")
    ort.InferenceSession(str(raw), so, providers=["CPUExecutionProvider"])


def main() -> int:
    ap = argparse.ArgumentParser(
        description="Export a pathology foundation model to ONNX for NXGraph")
    ap.add_argument("name", help="entry name in tools/pathology_models.json")
    ap.add_argument("--out", default=None,
                    help="output directory (default .state/pathology/<name>/)")
    ap.add_argument("--tiles", default=None,
                    help="directory of tile images (png/jpg/tif) to "
                         "preprocess into inputs; without it ONE seeded noise "
                         "tensor is written")
    ap.add_argument("--limit", type=int, default=16,
                    help="at most this many tiles (default 16)")
    ap.add_argument("--random-init", action="store_true",
                    help="architecture only, random weights, no download")
    args = ap.parse_args()

    import torch

    entry = load_entry(args.name)
    out = pathlib.Path(args.out) if args.out else (
        REPO_ROOT / ".state" / "pathology"
        / (args.name + ("-random" if args.random_init else "")))
    (out / "inputs").mkdir(parents=True, exist_ok=True)
    (out / "float").mkdir(parents=True, exist_ok=True)
    size = int(entry.get("input_size") or 224)

    print(f"model   {entry['name']}  ({entry.get('hf_id')})"
          + ("  [RANDOM WEIGHTS]" if args.random_init else ""))
    print(f"licence {entry.get('licence')}  gated={entry.get('gated')}")
    if entry.get("use_terms"):
        print(f"terms   {entry['use_terms']}")
    torch.manual_seed(0)
    model, mean, std, note = build_model(entry, args.random_init)
    if note:
        print(f"note    {note}")
    n_params = sum(p.numel() for p in model.parameters())
    print(f"params  {n_params / 1e6:.1f}M")

    x = torch.zeros(1, 3, size, size)
    # Raw export goes to its own sub-directory: above 2 GiB torch writes one
    # external-data file per tensor next to the model.
    import shutil
    raw_dir = out / "_raw"
    shutil.rmtree(raw_dir, ignore_errors=True)
    raw_dir.mkdir()
    raw = raw_dir / "model.onnx"
    with torch.no_grad():
        torch.onnx.export(model, (x,), str(raw), opset_version=17,
                          do_constant_folding=True, input_names=["x"],
                          output_names=["y"], dynamo=False)
    onnx_path = out / "model.onnx"
    for old in out.glob("model.onnx*"):
        old.unlink()
    fold_constants(raw, onnx_path)
    shutil.rmtree(raw_dir, ignore_errors=True)

    # Inputs.
    for old in (out / "inputs").glob("*.f32le"):
        old.unlink()
    for old in (out / "float").glob("*.f32le"):
        old.unlink()
    inputs = {}
    if args.tiles:
        exts = {".png", ".jpg", ".jpeg", ".tif", ".tiff", ".bmp", ".webp"}
        files = sorted(p for p in pathlib.Path(args.tiles).iterdir()
                       if p.suffix.lower() in exts)[:args.limit]
        if not files:
            die(f"no images in {args.tiles}")
        resize = int(entry.get("resize") or size)
        for p in files:
            inputs[p.stem] = preprocess(p, size, resize, mean, std,
                                        entry.get("resample", "bicubic"))
    else:
        rng = np.random.default_rng(0)
        inputs["noise0"] = rng.standard_normal(
            (1, 3, size, size)).astype(np.float32)

    import onnxruntime as ort
    sess = ort.InferenceSession(str(onnx_path),
                                providers=["CPUExecutionProvider"])
    out_dims = None
    for stem, arr in inputs.items():
        arr.astype("<f4").tofile(out / "inputs" / f"{stem}.f32le")
        y = sess.run(None, {"x": arr})[0]
        out_dims = list(y.shape)
        y.astype("<f4").tofile(out / "float" / f"{stem}.f32le")
    # Cross-check the folded ONNX against the torch model on one input.
    first = next(iter(inputs.values()))
    with torch.no_grad():
        want = model(torch.from_numpy(first)).numpy()
    got = sess.run(None, {"x": first})[0]
    drift = float(np.max(np.abs(got - want)))
    print(f"onnx    {onnx_path}  (max |onnx - torch| = {drift:.3e})")

    lora_gap = None
    if (entry.get("loader") or {}).get("kind") == "gigatime_flash" \
            and not args.random_init:
        # How much does the patch-embedding adapter the authors' notebook
        # ignores actually change the output?  Report it, decide nothing.
        alt, _, _, _ = _build_gigatime_flash(entry, entry["loader"], False,
                                             merge_patch_embed_lora=True)
        with torch.no_grad():
            alt_y = alt(torch.from_numpy(first)).numpy()
        d = np.abs(alt_y - want)
        lora_gap = {"max_abs": float(d.max()), "mean_abs": float(d.mean())}
        print(f"lora    patch-embed adapter merged vs ignored (notebook): "
              f"max |diff| = {lora_gap['max_abs']:.4f}, mean "
              f"{lora_gap['mean_abs']:.5f} (output units)")

    meta = {
        "name": entry["name"],
        "hf_id": entry.get("hf_id"),
        "random_init": bool(args.random_init),
        "noise_inputs": not args.tiles,
        "input_dims": [1, 3, size, size],
        "output_dims": out_dims,
        "embedding": entry.get("embedding"),
        "mean": list(map(float, mean)),
        "std": list(map(float, std)),
        "params": int(n_params),
        "inputs": sorted(inputs),
        "onnx_vs_torch_max_abs": drift,
        "task": entry.get("task"),
        "channels": (entry.get("loader") or {}).get("channels"),
        "patch_embed_lora_gap": lora_gap,
    }
    (out / "meta.json").write_text(json.dumps(meta, indent=1) + "\n")
    print(f"wrote   {len(inputs)} input(s) + float reference(s) to {out}")
    print(f"next    {sys.executable} tools/nxgraph_quant_report.py --dir {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
