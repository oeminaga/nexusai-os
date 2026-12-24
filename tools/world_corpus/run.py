#!/usr/bin/env python3
"""QEMU corpus generator for the agent world model (2026-12-02).

Training track T1 (docs/superpowers/plans/2026-12-02-world-model-training-track.md).
Boots N independent QEMU instances (RAM volume, no shared disk), and in each
episode randomises device state and runs random valid tool calls drawn from
the shipped manifests.  Every tool call writes one W1 row on the device
(src/kernel/world_state.rs); at the end of the episode the log is printed over
the console, the W1 rows are parsed with tools/world_features.py and saved.

Failures come from what really happens, not from fake injection (the existing
`fault inject` verbs only crash the kernel):
  * autonomy is randomised and ~40% of steps run as one-step PLANS
    (`agent world run <tool example>`), where the autonomy tier gates the
    command: a refused step is logged `out=denied` (typed commands are not
    tier-gated);
  * the virtio link is toggled through QMP `set_link` (the driver reads
    VIRTIO_NET_F_STATUS since 2026-12-02), so `net.link` really changes;
  * no model is loaded, so model-backed tools fail;
  * path arguments are drawn from existing and missing files.

No PHI: arguments are synthetic, and the device logs only their class.
Egress tools (web search, weather, remote vision) are excluded; net_reach is
pointed at the QEMU gateway or a TEST-NET address only.

    python3 tools/world_corpus/run.py --kernel <elf> --episodes 8 --steps 40 --parallel 4
"""

from __future__ import annotations

import argparse
import json
import os
import random
import sys
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
sys.path.insert(0, os.path.join(ROOT, "tools", "qemu_harness"))
sys.path.insert(0, os.path.join(ROOT, "tools"))

from harness import QemuConsole, qemu_virt_argv  # noqa: E402
from qmp import Qmp  # noqa: E402
import world_features  # noqa: E402

TOOLS_DIR = os.path.join(ROOT, ".agents", "nexusai", "tools")

# Never run: opens a window and blocks until it closes, or leaves the device.
EXCLUDE = {"monitor_open", "vision", "web_search", "weather", "agent_config"}
AUTONOMY = ["off", "advisory", "staged", "full"]
PATHS = [
    "/var/log/audit.log",
    "/var/log/console.log",
    "/etc/agentic/router.json",
    "/etc/agentic/world/facts.json",
    "/nope/missing.txt",
    "/var/log/does-not-exist.log",
]
WORDS = ["status", "guidelines", "hypertension", "firewall", "demo", "stop", "xyzzy"]
# 2026-12-22: the vitals tools only ever got PATHS / WORDS, so the shipped
# prior learned "vitals_show never works" (0 of 118) and the pre-run check
# held every signal read.  Mostly valid values, with some unknown ones.
TOOL_ARGS = {
    "vitals_show": ["hr", "spo2", "nibp", "abp", "etco2", "heart rate", "blood pressure", "temp_core", "rr", "xyzzy"],
    "vitals_sim": ["start icu", "start normal", "start hypotension", "start lead_off", "start demo", "stop",
                   "stop", "start the ward patient", "start icu bed=2", "start xyzzy"],
    "vitals_export": ["case_{n}", "case_{n}", "case_{n}", "Not A Name"],
}
HOSTS = ["10.0.2.2", "10.0.2.2 80", "192.0.2.1", "192.0.2.1 443"]


def load_tools() -> list[dict]:
    out = []
    for f in sorted(os.listdir(TOOLS_DIR)):
        d = json.load(open(os.path.join(TOOLS_DIR, f)))
        if d.get("egress") and d["name"] != "net_reach":
            continue
        if d["name"] in EXCLUDE or not d.get("plan_step", True):
            continue
        out.append(d)
    return out


def arg_for(tool: dict, rng: random.Random) -> str:
    if tool["name"] == "net_reach":
        return rng.choice(HOSTS)
    if tool["name"] in TOOL_ARGS:
        return rng.choice(TOOL_ARGS[tool["name"]]).replace("{n}", str(rng.randrange(10**6)))
    r = rng.random()
    if r < 0.4:
        return rng.choice(PATHS)
    if r < 0.6:
        return str(rng.choice([1, 8, 64, 512]))
    if r < 0.85:
        return rng.choice(WORDS)
    return " ".join(rng.sample(WORDS, 3))


def command_for(tool: dict, rng: random.Random) -> str:
    tpl = tool["cli_template"]
    return tpl.replace("{arg}", arg_for(tool, rng)) if "{arg}" in tpl else tpl


def set_link(q: Qmp, up: bool) -> None:
    # Qmp.command's first parameter is called `name`, which set_link also
    # needs as an argument, so the request is written directly.
    q._file.write((json.dumps({"execute": "set_link", "arguments": {"name": "net0", "up": up}}) + "\n").encode())
    q._read()


def example_for(tool: dict, rng: random.Random) -> "str | None":
    ex = tool.get("examples") or []
    return rng.choice(ex) if ex else None


def episode(idx: int, args: argparse.Namespace, tools: list[dict]) -> dict:
    """One episode; any harness failure ends THIS episode only (a hung
    console used to abort the whole batch, 2026-12-02 run: 69/200)."""
    path = os.path.join(args.out, f"ep{idx:05d}.w1")
    if os.path.exists(path):
        return {"episode": idx, "rows": -1, "bad_rows": 0, "secs": 0.0}
    try:
        return _episode(idx, args, tools, path)
    except Exception as e:  # noqa: BLE001 - keep the batch going
        print(f"ep{idx}: episode aborted: {e}", file=sys.stderr)
        return {"episode": idx, "rows": 0, "bad_rows": 0, "secs": 0.0}


def _episode(idx: int, args: argparse.Namespace, tools: list[dict], path: str) -> dict:
    rng = random.Random(args.seed * 100003 + idx)
    log = os.path.join(args.out, f"ep{idx:05d}.serial.log")
    sock = os.path.join(args.out, f".qmp{idx:05d}.sock")
    argv = qemu_virt_argv(args.kernel, cpu_args=args.qemu_cpu.split(), extra=[
        "-device", "virtio-gpu-pci",
        "-device", "virtio-net-pci,netdev=net0", "-netdev", "user,id=net0",
        "-qmp", f"unix:{sock},server=on,wait=off",
    ])
    rows: list[str] = []
    t0 = time.time()
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        q = Qmp(sock)
        link_up = True
        con.run("agent world log on", timeout=30)
        for step in range(args.steps):
            # State changes between tool calls (not themselves logged).
            if step % 8 == 0:
                con.run(f"agent autonomy {rng.choice(AUTONOMY)}", timeout=30)
            if rng.random() < 0.05:
                con.run("llm unload", timeout=60)
            if rng.random() < args.link_flip:
                link_up = not link_up
                set_link(q, link_up)
                time.sleep(1.5)  # netcfg polls the link from the main loop
            tool = rng.choice(tools)
            ex = example_for(tool, rng)
            if ex and rng.random() < args.plan_share:
                cmd = f"agent world run {ex}"
            else:
                cmd = command_for(tool, rng)
            try:
                if "world: type yes to run this plan" in con.run(cmd, timeout=args.cmd_timeout):
                    # The prior being replaced must not decide which rows exist.
                    con.run("yes", timeout=args.cmd_timeout)
            except Exception as e:
                # Cancel it (Ctrl-C) and go on; only a console that will not
                # come back ends the episode.  Seen 2026-12-02: a plan turn
                # with no route and no model printed nothing for minutes.
                print(f"ep{idx}: '{cmd}' did not return, sending Ctrl-C: {e}", file=sys.stderr)
                con.send_raw(b"\x03")
                try:
                    con.run("agent world show", timeout=60)
                except Exception as e2:
                    print(f"ep{idx}: console did not recover: {e2}", file=sys.stderr)
                    break
        out = con.run("agent world export rows", timeout=300)
        rows = [line.strip() for line in out.splitlines() if line.startswith("W1 ")]
    good = []
    for line in rows:
        try:
            world_features.parse_row(line)
            good.append(line)
        except (ValueError, KeyError):
            pass
    with open(path, "w") as fh:
        fh.write("".join(r + "\n" for r in good))
    return {"episode": idx, "rows": len(good), "bad_rows": len(rows) - len(good), "secs": round(time.time() - t0, 1)}


def summarize(out_dir: str) -> dict:
    outcomes: Counter = Counter()
    per_tool: Counter = Counter()
    rows = 0
    for f in sorted(os.listdir(out_dir)):
        if not f.endswith(".w1"):
            continue
        for line in open(os.path.join(out_dir, f)):
            r = world_features.parse_row(line)
            outcomes[r["out"]] += 1
            per_tool[r["tool"]] += 1
            rows += 1
    non_ok = rows - outcomes.get("ok", 0)
    return {
        "rows": rows,
        "outcomes": dict(outcomes),
        "non_ok_share": round(non_ok / rows, 3) if rows else 0.0,
        "tools": len(per_tool),
        "min_per_tool": min(per_tool.values()) if per_tool else 0,
        "per_tool": dict(per_tool.most_common()),
    }


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--kernel", required=True)
    ap.add_argument("--out", default=os.path.join(ROOT, ".state", "world_corpus"))
    ap.add_argument("--episodes", type=int, default=4)
    ap.add_argument("--steps", type=int, default=40)
    ap.add_argument("--parallel", type=int, default=4)
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--cmd-timeout", type=float, default=60.0)
    ap.add_argument("--qemu-cpu", default="-cpu max")
    ap.add_argument("--plan-share", type=float, default=0.4, help="share of steps run as one-step plans")
    ap.add_argument("--link-flip", type=float, default=0.08, help="per-step chance to toggle the virtio link")
    ap.add_argument("--tools", default="", help="only these tools (comma list), for `world_calibrate.py --replace`")
    ap.add_argument("--min-non-ok", type=float, default=0.10, help="smoke gate: share of non-ok outcomes")
    ap.add_argument("--min-per-tool", type=int, default=0, help="smoke gate: rows per tool")
    args = ap.parse_args()
    os.makedirs(args.out, exist_ok=True)
    tools = load_tools()
    if args.tools:
        want = set(args.tools.split(","))
        tools = [t for t in tools if t["name"] in want]
    print(f"world-corpus: {len(tools)} tools, {args.episodes} episodes x {args.steps} steps, {args.parallel} parallel")
    with ThreadPoolExecutor(max_workers=args.parallel) as pool:
        for r in pool.map(lambda i: episode(i, args, tools), range(args.episodes)):
            if r["rows"] >= 0:
                print(f"world-corpus: ep{r['episode']:05d} rows={r['rows']} bad={r['bad_rows']} {r['secs']}s")
    s = summarize(args.out)
    json.dump(s, open(os.path.join(args.out, "summary.json"), "w"), indent=2)
    print(
        f"world-corpus: {s['rows']} rows, outcomes {s['outcomes']}, non-ok {s['non_ok_share']:.1%}, "
        f"{s['tools']} tools, min/tool {s['min_per_tool']}"
    )
    ok = s["rows"] > 0 and s["non_ok_share"] >= args.min_non_ok and s["min_per_tool"] >= args.min_per_tool
    print("world-corpus: smoke gate " + ("PASS" if ok else "FAIL"))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
