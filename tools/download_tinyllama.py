#!/usr/bin/env python3
"""Download TinyLlama-1.1B-Chat-v1.0 weights + tokenizer for NXLLMPK1 packing."""
from huggingface_hub import snapshot_download

if __name__ == "__main__":
    path = snapshot_download(
        repo_id="TinyLlama/TinyLlama-1.1B-Chat-v1.0",
        cache_dir=".state/hf-cache",
        allow_patterns=[
            "*.safetensors",
            "config.json",
            "tokenizer.model",
            "tokenizer_config.json",
            "special_tokens_map.json",
            "generation_config.json",
        ],
    )
    print(f"DOWNLOAD_COMPLETE {path}")
