"""test-llm-cache: prompt→response cache + KV prefix memoization (2026-10-20).

Plan cyborg-dagger-lightray Step 7.  Boots the prepared LLM image
(`make prepare-llm-real-image`: Qwen2.5-1.5B flat pack at LBA 65535,
auto-loaded during boot — the same fixture test-console-chat and
test-agent-workflows use) and drives the two avoid-recompute layers
wired into `llm_engine` on 2026-10-20:

  a. `llm cache status` prints the `prompt cache:` line;
  b. an identical greedy `llm infer` pair — the second run replays the
     response from RAM and prints `prompt cache: hit reused=<n> tokens`
     (greedy-only gate: `llm sampling status` must report `(greedy)`);
  c. `llm kvmemo status` shows the live model's 64-token-block store;
  d. `llm kvmemo clear`, then infer P (>= 65 tokens, so one full block is
     captured), an unrelated SHORT infer (replaces the live KV cache so
     the next turn's reuse comes from the STORE, not the still-resident
     LCP rows), then P + suffix — the store `hits` counter must advance
     by exactly the number of captured blocks, which proves the memoized
     prefix resolved (chain-hash walk from the model seed, position-0
     contiguous by construction).  `kv_prefix_store::clear` zeroes but
     deliberately keeps the counters, so the assertions are deltas.

HVF/TCG mirror test-console-chat: TEST_QEMU_CPU / TEST_QEMU_ACCEL /
TEST_QEMU_MEM_MB env overrides; TCG `-cpu max` is the portable default.
The disk image path comes from NEXUSAI_LLM_CACHE_DISK (the Makefile
passes $(LLM_REAL_DISK_IMG)).
"""
import os
import re

from harness import BANNER, QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))

# ~10 tokens per repetition under the Qwen BPE (~100 tokens total): above
# the 65-token floor for one full 64-token memo block (capture requires
# prefill_end = len-1 >= BLOCK_TOKENS), below 128 so exactly ONE block is
# inserted, and the whole `llm infer raw 4 ...` line stays well under
# CLI_MAX_LINE (512).
PROMPT_P = "The quick brown fox jumps over the lazy dog." * 10
# P + suffix must keep tokens 0..64 bit-identical to P's: the only BPE
# pairs an append can change span the junction (~token 100), never the
# first memo block.
PROMPT_PS = PROMPT_P + " And then?"

INFER_TIMEOUT = 600  # TCG worst case; HVF finishes each infer in seconds


def kvmemo_live(con):
    """Parse the `kvmemo: live loaded=1 ...` status line into an int map."""
    out = con.run("llm kvmemo status", timeout=60)
    m = re.search(
        r"kvmemo: live loaded=1 enabled=\S+ budget_mib=(\d+) blocks=(\d+)"
        r" tokens=(\d+) bytes=(\d+) hits=(\d+) misses=(\d+) evictions=(\d+)",
        out,
    )
    assert m, f"kvmemo live status line missing/unparseable:\n{out}"
    keys = ("budget_mib", "blocks", "tokens", "bytes", "hits", "misses", "evictions")
    return dict(zip(keys, (int(g) for g in m.groups())))


def run(kernel, log, cpu_args):
    accel = os.environ.get("TEST_QEMU_ACCEL", "tcg")
    mem = os.environ.get("TEST_QEMU_MEM_MB", "2048")
    accel_args = []
    if accel == "hvf":
        cpu_args = ["-cpu", os.environ.get("TEST_QEMU_CPU", "host")]
        accel_args = ["-accel", "hvf"]
    disk = os.environ.get(
        "NEXUSAI_LLM_CACHE_DISK",
        os.path.join(REPO, ".state", "llm-preloaded-encrypted.img"),
    )
    argv = qemu_virt_argv(
        kernel,
        cpu_args=cpu_args,
        smp=1,
        mem=mem,
        extra=[
            *accel_args,
            "-device", "virtio-gpu-pci",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
            "-device", "virtio-blk-pci,drive=vdisk0",
        ],
    )
    with QemuConsole(argv, log) as con:
        con.boot(timeout=600)
        # The image's selected model eager-loads inside the boot window
        # (prepare-llm-real-image stages enabled=1/interactive/selected=0).
        con.wait_transcript(r"nexusai: llm selected model auto-loaded", timeout=60)
        out = con.run("llm status", timeout=60)
        assert re.search(r"LLM engine loaded=1", out), f"model not loaded:\n{out}"

        # The prompt cache is GREEDY-ONLY by design (a replayed answer
        # under temperature > 0 would defeat sampling); prove the gate is
        # open before relying on a hit below.
        out = con.run("llm sampling status", timeout=60)
        assert "(greedy)" in out, f"sampling is not greedy:\n{out}"

        # (a) status surface
        out = con.run("llm cache status", timeout=60)
        assert "prompt cache: enabled=" in out, f"cache status line missing:\n{out}"

        # (b) identical greedy prompt twice -> second run is a RAM replay
        con.run("llm cache clear", timeout=60)
        probe = "llm infer 8 cache probe echo"
        out = con.run(probe, timeout=INFER_TIMEOUT)
        assert "llm: inference failed" not in out, f"first infer failed:\n{out}"
        assert "llm: inference produced no output" not in out, (
            f"first infer produced no output (nothing cacheable):\n{out}"
        )
        out = con.run(probe, timeout=INFER_TIMEOUT,
                      expect=r"prompt cache: hit reused=[1-9][0-9]* tokens")

        # (c) kvmemo status surface
        st = kvmemo_live(con)

        # (d) capture P's block(s), drop the live KV with an unrelated
        # short infer, then re-resolve the shared prefix from the store.
        con.run("llm kvmemo clear", timeout=60)
        out = con.run(f"llm infer raw 4 {PROMPT_P}", timeout=INFER_TIMEOUT)
        assert "llm: inference failed" not in out, f"infer P failed:\n{out}"
        st = kvmemo_live(con)
        assert st["blocks"] >= 1, f"no memo block captured for P:\n{st}"
        assert st["tokens"] == st["blocks"] * 64, f"partial block in store:\n{st}"
        hits_before = st["hits"]
        blocks_before = st["blocks"]
        out = con.run("llm infer raw 4 Something entirely different about seashells",
                      timeout=INFER_TIMEOUT)
        assert "llm: inference failed" not in out, f"middle infer failed:\n{out}"
        out = con.run(f"llm infer raw 4 {PROMPT_PS}", timeout=INFER_TIMEOUT)
        assert "llm: inference failed" not in out, f"infer P+suffix failed:\n{out}"
        st = kvmemo_live(con)
        assert st["hits"] == hits_before + blocks_before, (
            f"store did not re-resolve P's prefix: hits {hits_before} -> "
            f"{st['hits']}, wanted +{blocks_before}"
        )

    con.assert_transcript(BANNER, "missing CLI banner")
    con.assert_not_transcript(r"llm: inference failed", "an inference failed")
