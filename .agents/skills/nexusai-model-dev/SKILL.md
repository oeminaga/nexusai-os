---
name: nexusai-model-dev
description: Build a model for NexusAI OS - train or fine-tune on the host, convert ONNX (MLP, CNN, vision transformer, detector, segmenter) to .nxgraph, export a scikit-learn pipeline, pack a Hugging Face or GGUF language model as .nxllm, quantize, check accuracy against the original, sign and put it on a device. Use for "convert my model", "run this ONNX/PyTorch/scikit-learn model on the device" and quantization or accuracy problems.
---

# Building models for NexusAI OS

Work in the NexusAI OS repository root. Training happens on the host; the
device runs the converted model. To load or switch models on a device use
`nexusai-models`; to call one from an app use `nexusai-ai`.

## Pick the path

| Source model | Tool | On the device |
| --- | --- | --- |
| PyTorch, TensorFlow or other network, exported to ONNX | `tools/onnx_to_nxgraph.py` | `nn.NxModel(path)` |
| Detector or segmenter for live video | the same, with the shapes below | `detect on model=<path>` |
| Fitted scikit-learn estimator or pipeline | `tools/sklearn_export.py` | `sklearn.load_model(path, signed=True)` |
| Small table data, trained on the device | none | `sklearn` `fit` / `predict` / `save` |
| Language model, GGUF | `tools/gguf_to_nxllm.py` | the `llm` commands |
| Language model, Hugging Face safetensors | `tools/pack_llm_v2.py` | the `llm` commands |
| Whisper speech to text | `tools/pack_whisper.py` | `listen` |

The device does not train neural networks. Fine-tune on the host, then
convert.

Take only models whose licence allows the use, and never commit weights: keep
them in `.state/`. **Pickle, joblib and PyTorch checkpoint files can run code
when loaded.** Open only files the user made or trusts; prefer safetensors,
GGUF or ONNX.

## Before converting

Keep a held-out test set and measure the original model on it first. Without
that number nobody can say what quantization cost. Write down the exact
preprocessing (size, crop, channel order, mean, standard deviation) and the
class names: they are not stored in the converted file.

## ONNX to .nxgraph

Read `docs/npu/nxgraph.md`: supported operators, limits and arithmetic.

```bash
.venv/bin/python3 tools/onnx_to_nxgraph.py model.onnx .state/model.nxgraph \
  --random-input 1 --golden .state/model-golden
```

- Export with fixed input shapes and batch size 1. An unsupported operator is
  a compile error that names it. Change the model or the export; never drop
  an operator to get through.
- The tool compares float with int8 arithmetic and prints
  `SELF-CHECK PASS`. A random input proves the conversion, not the accuracy:
  use a real sample with `--emit-input sample.npy`, then score the held-out
  set.
- Weights and activations are int8. If accuracy drops too far, look at the
  layer errors it prints, and consider quantization-aware training.
- Input and output are little-endian float32.

A shape with no prepared NPU program runs on the CPU. For the NPU, run
`make gen-nxgraph-blobs MODEL=.state/model.nxgraph` and rebuild the kernel.

For `detect` (at most 64 MiB, input `[1,3,H,W]`, RGB, 0 to 1):

- detector output `[1, 4 + classes, anchors]`: centre x, centre y, width and
  height in input pixels, then class probabilities after the sigmoid, with no
  objectness row and no built-in NMS (the YOLOv8 export form);
- segmenter output `[1, classes, 90, 160]`, class 0 = background.

## scikit-learn

Read "Persistence and signed host models" in `docs/python_api/sklearn.md`: it
lists every supported estimator.

```bash
.venv-wm/bin/python tools/sklearn_export.py --model .state/model.joblib \
  --out .state/model.nxsk.json --check-input .state/check-rows.json
```

`.venv-wm` stands for any Python with scikit-learn and joblib installed.
Always pass `--check-input` with real rows: it compares the predictions with
scikit-learn before writing. The device refuses an unsigned host model.
Signing (`tools/sign_config.py sign ... --role config`) is the user's act: run
it only on request, pass keys by path, never read or print them, and sign for
the exact path the file will have on the device.

## Language models

```bash
.venv/bin/python3 tools/gguf_to_nxllm.py model.gguf --out .state/model.nxllm
```

- Architectures: `llama`, `gemma2`, `gemma3`, `phi3`, `qwen2`, `qwen3`,
  `olmoe`. BitNet b1.58 goes through `tools/pack_llm_v2.py` from its
  safetensors (`make pack-bitnet-2b`); never turn another model into a ternary
  one. Another architecture needs kernel work (`nexusai-os-dev`); do not force
  `--arch`.
- For 8-bit or the 2- and 3-bit expert formats start from an F16 or Q8 file,
  never from Q4: a second quantization adds its error to the first.
- Check the host's memory first. Packing a 4-billion-parameter model took
  about 21 GB.
- A LoRA or other adapter must be merged into the base model first.
- Compare the packed model with the original on the same prompts, greedy.
- Putting a pack into an image is described in `nexusai-models`.

## Test, then put it on a device

| Changed | Run |
| --- | --- |
| The NXGraph compiler or runtime | `make test-nxgraph-fidelity`, `make test-nxgraph`, `make test-nxgraph-python` |
| The scikit-learn exporter | `make test-sklearn-export` |
| A language-model packer | the matching `make test-llm-*` target (`make help`) |

These test the tools with the repository's own models. For a new model, run
it on the device or in QEMU with the golden input and compare its output with
the golden output.

Copying a file changes the device, so confirm the target host with the user
first. `/opt/nxmodels/` is the writable folder for models:

```bash
python3 tools/nxdev.py --host 127.0.0.1 --port 2222 --user admin \
  --identity /path/to/admin_key --known-hosts /path/to/known_hosts \
  push .state/model.nxgraph /opt/nxmodels/model.nxgraph
```

## Finish with evidence

Report the source model and its licence, the command, the original and the
converted score on the same data, the file size, and where it ran. If accuracy
was not measured, say so. Stand-in models with random weights show only that
the pipeline runs. Never describe a model as diagnostic, clinically validated
or certified.
