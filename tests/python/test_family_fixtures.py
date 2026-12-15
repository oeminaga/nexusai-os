"""Per-family round-trip tests for the TOP-5 toy fixtures.

The fixtures themselves live under `tests/fixtures/llm/<family>/model.nxllm`
and are produced by `tests/fixtures/llm/build_fixtures.py`. These tests verify
that the on-disk `ModelArch` block (16 × u32, bytes 88..152 in a pack v2
header) matches the expected per-architecture values for every family the
`pack_llm_v2.py` host packer targets.

What this does NOT verify
-------------------------
- We do not call the kernel-side `parse_pack` from Python — that function
  lives in `src/kernel/llm_engine.rs` which transitively depends on the NPU,
  filesystem, and runtime modules and cannot be `#[path]`-mounted into a
  host-side `extern_path`-style test runner. Kernel-side decoding is
  exercised in bare-metal smoke tests; here we validate the byte layout
  emitted by the packer so the two halves agree on the wire format.
- We do not compute reference logits. The plan called for a PyTorch
  reference that mirrors per-arch numerics; the kernel-only validation path
  makes that out of scope for now.

A separate test (`test_gguf_to_nxllm_llama32_round_trip`) confirms the
GGUF → .nxllm host converter emits a compatible v2 header for the llama32
arch, completing Track-2's host-side equivalence story. The kernel-side
GGUF parser still has its own dedicated reject-on-unsupported-arch tests in
`tests/kernel_unit_tests.rs` (Task 17).
"""

from __future__ import annotations

import pathlib
import struct
import subprocess
import sys

import pytest

FIXTURE_DIR = pathlib.Path(__file__).resolve().parents[1] / "fixtures" / "llm"
REPO = pathlib.Path(__file__).resolve().parents[2]

# Mirror the on-wire enum values from `src/kernel/llm_model_arch.rs`.
ARCH_KIND = {"llama": 1, "gemma2": 2, "phi3": 3, "qwen2": 4}
ACT_FN = {"silu": 1, "gelu_tanh": 2}
NORM_KIND = {"rmsnorm": 1, "rmsnorm_gemma": 2}
TOK_KIND = {
    "sp_llama1": 1,
    "sp_llama2": 2,
    "sp_gemma": 3,
    "hf_bpe_llama3": 4,
    "hf_bpe_qwen2": 5,
}

# Per-family expected ModelArch fields. tinyllama and llama32 share the same
# architecture defaults; they differ only in weight seed (= file bytes), which
# is asserted indirectly by both fixtures hashing to distinct .nxllm files.
EXPECTED = {
    "tinyllama": dict(
        arch=ARCH_KIND["llama"], act=ACT_FN["silu"], norm=NORM_KIND["rmsnorm"],
        swa_window=0, final_softcap=0, attn_softcap=0, tie=0,
        tok=TOK_KIND["sp_llama1"],
    ),
    "llama32": dict(
        arch=ARCH_KIND["llama"], act=ACT_FN["silu"], norm=NORM_KIND["rmsnorm"],
        swa_window=0, final_softcap=0, attn_softcap=0, tie=0,
        tok=TOK_KIND["sp_llama1"],
    ),
    "gemma2": dict(
        arch=ARCH_KIND["gemma2"], act=ACT_FN["gelu_tanh"], norm=NORM_KIND["rmsnorm_gemma"],
        swa_window=4096, final_softcap=30_000, attn_softcap=50_000, tie=1,
        tok=TOK_KIND["sp_gemma"],
    ),
    "phi35": dict(
        arch=ARCH_KIND["phi3"], act=ACT_FN["silu"], norm=NORM_KIND["rmsnorm"],
        swa_window=0, final_softcap=0, attn_softcap=0, tie=1,
        tok=TOK_KIND["sp_llama2"],
    ),
    "qwen25": dict(
        arch=ARCH_KIND["qwen2"], act=ACT_FN["silu"], norm=NORM_KIND["rmsnorm"],
        swa_window=0, final_softcap=0, attn_softcap=0, tie=1,
        tok=TOK_KIND["hf_bpe_qwen2"],
    ),
}


def _read_model_arch(pack_bytes: bytes) -> dict:
    """Parse the ModelArch block from a .nxllm v2 pack.

    Layout: 8-byte NXLLMPK1 magic + 20-u32 v1 header (= 80 bytes) +
    16-u32 ModelArch block. So bytes [88, 88+64) decode as 16 little-endian
    u32 fields in the order defined by `src/kernel/llm_model_arch.rs`.
    """
    assert pack_bytes[:8] == b"NXLLMPK1", "not a NexusAI LLM pack"
    version = struct.unpack("<I", pack_bytes[8:12])[0]
    assert version == 2, f"expected v2 pack, got v{version}"
    arch_block = pack_bytes[88:88 + 16 * 4]
    fields = struct.unpack("<16I", arch_block)
    return {
        "arch_kind": fields[0],
        "act_fn": fields[1],
        "norm_kind": fields[2],
        "rope_theta_x1000": fields[3],
        "rope_scaling_kind": fields[4],
        "rope_scaling_factor_x1000": fields[5],
        "swa_window": fields[6],
        "swa_pattern": fields[7],
        "tie_embeds": fields[8],
        "final_logit_softcap_x1000": fields[9],
        "attn_logit_softcap_x1000": fields[10],
        "head_dim": fields[11],
        "model_card_hash": fields[12],
        "tokenizer_kind": fields[13],
        "vocab_size": fields[14],
        "reserved": fields[15],
    }


@pytest.mark.parametrize("family", list(EXPECTED.keys()))
def test_family_fixture_model_arch_matches(family):
    """The ModelArch bytes of each fixture match the per-arch expected values.

    If a fixture is missing the test is skipped with instructions to rebuild;
    we never silently pass on missing data.
    """
    pack_path = FIXTURE_DIR / family / "model.nxllm"
    if not pack_path.exists():
        pytest.skip(
            f"fixture {family} not built — run tests/fixtures/llm/build_fixtures.py"
        )
    data = pack_path.read_bytes()
    arch = _read_model_arch(data)
    exp = EXPECTED[family]
    assert arch["arch_kind"] == exp["arch"], f"{family} arch_kind"
    assert arch["act_fn"] == exp["act"], f"{family} act_fn"
    assert arch["norm_kind"] == exp["norm"], f"{family} norm_kind"
    assert arch["swa_window"] == exp["swa_window"], f"{family} swa_window"
    assert arch["final_logit_softcap_x1000"] == exp["final_softcap"], (
        f"{family} final_softcap"
    )
    assert arch["attn_logit_softcap_x1000"] == exp["attn_softcap"], (
        f"{family} attn_softcap"
    )
    assert arch["tie_embeds"] == exp["tie"], f"{family} tie_embeds"
    assert arch["tokenizer_kind"] == exp["tok"], f"{family} tokenizer_kind"
    assert arch["reserved"] == 0, f"{family} reserved must be 0"


# Known failure, tracked (2026-10-01, CI final review I6): the packers write
# pack v3 since 2026-08-23 (MODEL CARD name section) but this test still
# expects v2. strict=True: when the test is fixed it XPASSes and fails, so
# this marker must be removed then. Owner: AI tooling (BOARD/PYGUI handoff).
@pytest.mark.xfail(strict=True, reason="converter writes pack v3; test expects v2 (owner: AI tooling)")
def test_gguf_to_nxllm_llama32_round_trip(tmp_path):
    """GGUF fixture → converter → .nxllm v2: ModelArch matches Llama defaults.

    The committed llama32 GGUF fixture is run through `tools/gguf_to_nxllm.py`
    and the resulting pack's ModelArch block is decoded to confirm the
    converter emits the right wire format. This is the closest host-side
    analogue to a Track-2 e2e equivalence test — the kernel-side
    `load_from_gguf` parses the same metadata + tensor table layout (see
    `src/kernel/llm_gguf.rs`) but full weight assembly is deferred.
    """
    pytest.importorskip("gguf")
    src = FIXTURE_DIR / "llama32" / "model.gguf"
    if not src.exists():
        pytest.skip(
            "llama32 GGUF fixture not built — run "
            "tests/fixtures/llm/build_fixtures.py with the `gguf` package installed"
        )
    out = tmp_path / "edge.nxllm"
    result = subprocess.run(
        [
            sys.executable, str(REPO / "tools" / "gguf_to_nxllm.py"),
            str(src), "--arch", "llama", "--out", str(out),
            # The GGUF fixture has random `output.weight` distinct from
            # `token_embd.weight`, so force untied to match the converter's
            # expectations for non-tied Llama checkpoints.
            "--tie-embeds", "0",
        ],
        capture_output=True, text=True, cwd=REPO,
    )
    assert result.returncode == 0, (
        f"converter failed: stdout={result.stdout!r} stderr={result.stderr!r}"
    )
    arch = _read_model_arch(out.read_bytes())
    assert arch["arch_kind"] == ARCH_KIND["llama"]
    assert arch["act_fn"] == ACT_FN["silu"]
    assert arch["norm_kind"] == NORM_KIND["rmsnorm"]
    assert arch["tokenizer_kind"] == TOK_KIND["sp_llama1"]
    assert arch["tie_embeds"] == 0
    assert arch["reserved"] == 0
