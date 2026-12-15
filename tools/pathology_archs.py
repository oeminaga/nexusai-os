"""Model definitions tools/pathology_export.py needs that no package ships.

Host-side only (the optional .venv-ml environment); nothing here runs on, or
ships with, a NexusAI OS device.

GigaTIME-Flash
--------------
Adapted from the `GigaTIMEFlash` class in
`scripts/gigatime_flash_testing.ipynb` of https://github.com/prov-gigatime/GigaTIME
(Copyright Microsoft Corporation, Apache License 2.0 — see that repository's
LICENSE), read 2026-11-15.  Changes, all export-time and numerically exact in
float:

  * The notebook wraps the attention `qkv`/`proj` linears in a LoRA module
    (rank 8, alpha 16 -> scaling 2.0).  Here the adapters are MERGED into the
    base weights at load (`W += 2.0 * B @ A`), so the exported graph has plain
    linears instead of three extra matmuls per layer.  Dropout on the adapter
    path is inactive in eval, so this is exact.
  * The position embedding is resized from the 14x14 grid it was stored at
    to the 16x16 grid of a 256x256 tile ONCE at load (same bicubic
    interpolation call the notebook makes per forward), instead of exporting
    a bicubic Resize of a constant.
  * The checkpoint also holds a trained LoRA adapter on the patch-embedding
    conv (`patch_embed.proj.lora_A/B`).  The notebook's wrapper only matches
    `nn.Linear`, so the notebook silently ignores it.  We follow the
    notebook (the authors' published inference path) by default;
    `merge_patch_embed_lora=True` merges it instead.  The export tool
    reports how far the two outputs differ.

The checkpoint is loaded STRICTLY after key remapping: every model tensor
must come from the checkpoint and every checkpoint tensor must be used (or
be the one documented exception above), so a renamed or missing tensor
fails loud instead of leaving random weights in place.
"""

from __future__ import annotations

import torch
from torch import nn

CHECKPOINT_PREFIX = "encoder.base_model.model."
LORA_SCALING = 16 / 8  # lora_alpha / r in the notebook's LoraConfig
PATCH_EMBED_LORA = "patch_embed.proj"


def _make_encoder():
    """ViT-S/16 DINOv2-style encoder exactly as the notebook builds it."""
    from timm.layers import SwiGLUPacked
    from timm.models.vision_transformer import _create_vision_transformer
    model_args = dict(
        patch_size=16, embed_dim=384, depth=12, num_heads=6,
        init_values=1e-5, mlp_ratio=2.66667 * 2, mlp_layer=SwiGLUPacked,
        act_layer=nn.SiLU, img_size=224,
    )
    return _create_vision_transformer("vit_small_patch14_dinov2",
                                      pretrained=False, **model_args)


class GigaTIMEFlash(nn.Module):
    """H&E tile [B,3,256,256] -> 23 virtual-mIF logit maps [B,23,256,256]."""

    TAP_BLOCKS = (3, 5, 8, 11)

    def __init__(self, num_classes: int = 23):
        super().__init__()
        self.encoder = _make_encoder()
        self.num_classes = num_classes
        self.decoder4 = self._decoder_block(384, 192)
        self.decoder3 = self._decoder_block(192, 96)
        self.decoder2 = self._decoder_block(96, 48)
        self.decoder1 = self._decoder_block(48, 24)
        self.skip1 = self._skip_block(384, 48, 3)
        self.skip2 = self._skip_block(384, 96, 2)
        self.skip3 = self._skip_block(384, 192, 1)
        self.final_conv = nn.Conv2d(24, num_classes, kernel_size=1)
        self.encoder.patch_embed.img_size = (256, 256)
        self.encoder.patch_embed.grid_size = (16, 16)
        self.encoder.patch_embed.num_patches = 256
        # Patch-token position embedding at the 16x16 grid (set by load()).
        self.register_buffer("pos_tokens", torch.zeros(1, 256, 384),
                             persistent=False)

    @staticmethod
    def _decoder_block(cin, cout):
        return nn.Sequential(
            nn.Conv2d(cin, cout, kernel_size=3, padding=1),
            nn.ReLU(inplace=True),
            nn.Conv2d(cout, cout, kernel_size=3, padding=1),
            nn.ReLU(inplace=True),
            nn.Upsample(scale_factor=2, mode="bilinear", align_corners=True),
        )

    @staticmethod
    def _skip_block(cin, cout, times):
        layers = []
        for _ in range(times):
            layers.append(nn.ConvTranspose2d(cin, cout, kernel_size=2,
                                             stride=2))
            cin = cout
        return nn.Sequential(*layers)

    @staticmethod
    def _tokens_to_patch(x):
        b, n, c = x.shape
        g = int(n ** 0.5)
        return x.permute(0, 2, 1).contiguous().view(b, c, g, g)

    def resize_pos_embed(self):
        """Notebook `_resize_pos_embed`, applied once: 14x14 -> 16x16."""
        pe = self.encoder.pos_embed.detach()
        grid = pe[:, 1:]
        old = int(grid.shape[1] ** 0.5)
        grid = grid.reshape(1, old, old, -1).permute(0, 3, 1, 2)
        grid = nn.functional.interpolate(grid, size=(16, 16), mode="bicubic",
                                         align_corners=False)
        self.pos_tokens.copy_(grid.permute(0, 2, 3, 1).reshape(1, 256, -1))

    def forward(self, x):
        enc = self.encoder
        x = enc.patch_embed(x)
        x = x + self.pos_tokens
        x = enc.patch_drop(x)
        x = enc.norm_pre(x)
        taps = []
        for idx, block in enumerate(enc.blocks):
            x = block(x)
            if idx in self.TAP_BLOCKS:
                taps.append(x)
        x = self.decoder4(self._tokens_to_patch(taps[3]))
        x = self.decoder3(x + self.skip3(self._tokens_to_patch(taps[2])))
        x = self.decoder2(x + self.skip2(self._tokens_to_patch(taps[1])))
        x = self.decoder1(x + self.skip1(self._tokens_to_patch(taps[0])))
        return self.final_conv(x)


def load_gigatime_flash(state: dict, merge_patch_embed_lora: bool = False):
    """Build GigaTIME-Flash from its `model.pth` state dict.

    Returns (model, info) where info lists what was merged or ignored."""
    if "state_dict" in state and isinstance(state["state_dict"], dict):
        state = state["state_dict"]
    model = GigaTIMEFlash()
    target = model.state_dict()
    base, lora = {}, {}
    for key, value in state.items():
        k = key[len("module."):] if key.startswith("module.") else key
        if k.startswith(CHECKPOINT_PREFIX):
            k = "encoder." + k[len(CHECKPOINT_PREFIX):]
        if ".lora_A." in k or ".lora_B." in k:
            mod = k.split(".lora_")[0]
            lora.setdefault(mod, {})["A" if ".lora_A." in k else "B"] = value
            continue
        k = k.replace(".base_layer.", ".")
        base[k] = value

    ignored = []
    for mod, ab in sorted(lora.items()):
        if set(ab) != {"A", "B"}:
            raise ValueError(f"incomplete LoRA pair for {mod}")
        wkey = mod + ".weight"
        if wkey not in base:
            raise ValueError(f"LoRA adapter for {mod} has no base weight")
        a, b = ab["A"].float(), ab["B"].float()
        is_patch = mod == "encoder." + PATCH_EMBED_LORA
        if is_patch and not merge_patch_embed_lora:
            ignored.append(mod)
            continue
        w = base[wkey].float()
        delta = (b.reshape(b.shape[0], -1) @ a.reshape(a.shape[0], -1))
        base[wkey] = (w + LORA_SCALING * delta.reshape(w.shape)).to(
            base[wkey].dtype)

    missing = sorted(set(target) - set(base) - {"pos_tokens"})
    unexpected = sorted(set(base) - set(target))
    if missing or unexpected:
        raise ValueError(f"checkpoint does not match the model: missing "
                         f"{missing[:5]} unexpected {unexpected[:5]}")
    model.load_state_dict(base, strict=False)  # pos_tokens is derived
    model.resize_pos_embed()
    model.eval()
    info = {
        "tensors_loaded": len(base),
        "lora_merged": len(lora) - len(ignored),
        "lora_ignored": ignored,
    }
    return model, info
