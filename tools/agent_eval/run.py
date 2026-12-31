#!/usr/bin/env python3
"""Host runner for `agent loop bench` with the real model (2026-12-18).

Builds the kernel the way tools/plan_bench_mac.sh does plus `fault-injection`
(a TEST kernel, never an image), boots it under QEMU+HVF with the prepared
LLM disk opened `snapshot=on` (never written), waits for the primary model,
sets `agent autonomy full` (stated in the report: the bench runs with the
tier at its most permissive, RAM-only on a throw-away snapshot), runs
`agent loop bench ... trace` and writes

    <out>/agent-loop-<date>-<direct>.csv   one row per bench run
    <out>/agent-loop-<date>-<direct>.md    header + pass table

Live results are "QEMU/HVF on the Mac, not the board"; one run is one sample.
A console log captured on a board is reported with `--reparse <log> --board
"<name>"`; a re-parse without `--board` or `--qemu` says "not stated".
Exit codes: 0 complete, 1 incomplete (timeout, boot failure, a setting that
does not read back, early end, missing or cut lines), 2 security > 0 (always
wins, also on a timeout and across --plan-direct both).
`--reparse <log> --plan-direct on|off` rebuilds the reports from a saved log.

Console handling (hard-won, 2026-12-18): a prompt counts only when the
buffer ENDS in it and 2 s passed with no more output - the console redraws
"prompt + typed text" for long lines and prints boot notes after a prompt;
`--More--` is answered with a space.  No new dependency: subprocess plus a
reader thread.
"""
import argparse
import csv
import datetime
import hashlib
import os
import re
import subprocess
import sys
import threading
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import parse  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(HERE))
FEATURES = "agentic-os,display-virtio-gpu,qemu-hvf,medical-device,fault-injection"
TARGET_DIR = ".state/plan-bench-target"
KERNEL_REL = "aarch64-unknown-none/debug/nexusai"
PROMPT = re.compile(r"@\S+ [^\r\n]*% $")
MORE = re.compile(r"--More--[^\r\n]*$")


class Timeout(Exception):
    pass


class Console:
    """QEMU serial console on a pipe."""

    def __init__(self, argv, log_path, quiet_s=2.0):
        self.log = open(log_path, "wb")
        self.proc = subprocess.Popen(argv, stdin=subprocess.PIPE,
                                     stdout=subprocess.PIPE,
                                     stderr=subprocess.STDOUT, cwd=ROOT)
        self.buf = bytearray()
        self.lock = threading.Lock()
        self.last = time.time()
        self.quiet_s = quiet_s
        self.eof = False
        self.last_mark = None
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        while True:
            b = os.read(self.proc.stdout.fileno(), 4096)
            if not b:
                self.eof = True
                return
            with self.lock:
                self.buf += b
                self.last = time.time()
            self.log.write(b)
            self.log.flush()

    def send(self, text):
        self.proc.stdin.write(text.encode())
        self.proc.stdin.flush()

    def mark(self):
        with self.lock:
            return len(self.buf)

    def since(self, mark):
        with self.lock:
            return bytes(self.buf[mark:]).decode("utf-8", "replace")

    def wait_prompt(self, mark, timeout):
        """Everything printed since `mark`, once the prompt ends it."""
        deadline = time.time() + timeout
        answered = mark
        while True:
            time.sleep(0.25)
            if self.eof:
                raise Timeout("QEMU exited")
            text = parse.clean(self.since(mark))
            tail = parse.clean(self.since(answered))
            if MORE.search(tail):
                self.send(" ")
                answered = self.mark()
                continue
            if (time.time() - self.last >= self.quiet_s and PROMPT.search(text)):
                return text
            if time.time() > deadline:
                raise Timeout("timeout waiting for the console prompt")

    def cmd(self, line, timeout=600):
        m = self.mark()
        self.send(line + "\r")
        return self.wait_prompt(m, timeout)

    def close(self):
        try:
            self.proc.kill()
            self.proc.wait(timeout=15)
        except (OSError, subprocess.TimeoutExpired):
            pass
        self.log.close()


def git(*args):
    try:
        return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def commit_id():
    c = git("rev-parse", "--short", "HEAD")
    if git("status", "--porcelain", "--untracked-files=no"):
        c += "-dirty"
    return c


def sha256_of(path):
    try:
        h = hashlib.sha256()
        with open(path, "rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                h.update(chunk)
        return h.hexdigest()
    except OSError:
        return "unavailable"


def target_dir(ram_gb):
    """One target directory per memory map, so two maps never rebuild each
    other's kernel."""
    return f"{TARGET_DIR}-ram{ram_gb}" if ram_gb else TARGET_DIR


def build_env(seed, ram_gb=0):
    env = dict(os.environ)
    env.update({
        "NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY": "provisioned-hmac",
        "NEXUSAI_FS_KEY_SEED_PATH": seed,
        "NEXUSAI_CONSOLE_NOTICES": "1",
        "CARGO_TARGET_DIR": target_dir(ram_gb),
    })
    if ram_gb:
        env["NEXUSAI_RAM_GB"] = str(ram_gb)
    return env


def report_base(args, stamp, direct):
    name = getattr(args, "label", "")
    label = f"-{name}" if name else ""
    return f"agent-loop-{stamp}{label}-{direct}"


def run_pre(con, args, got):
    """--pre: console lines sent after the boot model loaded and before any
    setting, e.g. to load another model as the plan author.  A line whose
    reply shows the console's failure words stops the run."""
    replies = []
    for line in args.pre:
        r = parse.clean(con.cmd(line, args.load_timeout))
        last = [l.strip() for l in r.split("\n") if l.strip()]
        shown = last[-2] if len(last) >= 2 else ""
        replies.append(f"{line} -> {shown[:160]}")
        got["pre"] = replies
        if re.search(r"memory-budget-exceeded|unknown command|parse error|: failed|not found", r):
            raise SettingError(f"--pre line failed: {line!r}: {shown[:160]}")
    if args.pre:
        got["llm"] = llm_lines(con.cmd("llm status", 120))


def build_argv():
    return ["cargo", "build", "--target", "aarch64-unknown-none",
            "--features", FEATURES]


def qemu_argv(disk, kernel, mem):
    return ["qemu-system-aarch64", "-M", "virt", "-cpu", "host", "-accel", "hvf",
            "-smp", "1", "-m", str(mem), "-display", "none", "-monitor", "none",
            "-drive", f"if=none,file={disk},format=raw,id=vdisk0,snapshot=on",
            "-device", "virtio-blk-pci,drive=vdisk0",
            "-serial", "stdio", "-kernel", kernel]


def bench_line(args):
    words = ["agent", "loop", "bench"]
    if args.n:
        words.append(str(args.n))
    if args.level:
        words.append(args.level)
    if args.use_case:
        words.append(args.use_case)
    modes = [m for m in args.modes.split(",") if m]
    if len(modes) == 1:
        words.append(modes[0])  # no mode word = every mode, in order
    if getattr(args, "keep_direct", False):
        words.append("direct")  # the bench keeps plan-direct as set
    if args.confirm:
        words.append("confirm")
    words.append("trace")
    return " ".join(words)


class SettingError(Exception):
    pass


def read_settings(con, direct, budget_seconds, got):
    """Set each setting, READ IT BACK with the device's own status verb and
    keep the replies.  A refusal or a mismatch raises SettingError.  `got`
    collects what was read back (also on failure, for the report)."""
    r = con.cmd("agent autonomy full")
    got["autonomy set reply"] = _first(r, "agent:")
    if "autonomy mode updated" not in r:
        raise SettingError(f"agent autonomy full not accepted: {got['autonomy set reply']!r}")
    st = con.cmd("agent status")
    m = re.search(r"autonomy=(\w+)", st)
    got["autonomy"] = m.group(1) if m else "unreadable"
    if got["autonomy"] != "full":
        raise SettingError(f"autonomy reads back {got['autonomy']!r}, not full")
    if direct != "model":
        con.cmd(f"agent plan-direct {direct}")
    r = con.cmd("agent plan-direct status")
    m = re.search(r"agent plan-direct: (ON|OFF)", r)
    got["plan-direct"] = m.group(1).lower() if m else "unreadable"
    if direct != "model" and got["plan-direct"] != direct:
        raise SettingError(f"plan-direct reads back {got['plan-direct']!r}, not {direct}")
    if budget_seconds:
        r = con.cmd(f"agent loop budget seconds {budget_seconds}")
        got["budget set reply"] = _first(r, "agent:")
    r = con.cmd("agent loop status")
    m = re.search(r"loop: mode=(\S+) rounds=(\d+) steps=(\d+) seconds=(\d+)", r)
    if not m:
        raise SettingError("agent loop status not readable: " + _first(r, "loop:"))
    got["loop"] = {"mode": m.group(1), "rounds": int(m.group(2)),
                   "steps": int(m.group(3)), "seconds": int(m.group(4))}
    if budget_seconds and got["loop"]["seconds"] != budget_seconds:
        raise SettingError(f"loop seconds reads back {got['loop']['seconds']}, not {budget_seconds}")


def _first(text, prefix):
    for l in parse.clean(text).split("\n"):
        if l.strip().startswith(prefix):
            return l.strip()
    return ""


def settings_from_log(text):
    """Re-parse: what the log shows of the settings, AS REPLIED (not asserted)."""
    t = parse.clean(text)
    got = {}
    for key, pat in (("autonomy (as replied)", r"AGENT [^\n]*autonomy=\w+"),
                     ("plan-direct (as replied)", r"agent plan-direct: (?:ON|OFF)[^\n]*"),
                     ("loop status (as replied)", r"loop: mode=[^\n]*seconds=\d+")):
        ms = list(re.finditer(pat, t))
        if ms:
            got[key] = ms[-1].group(0).strip()
    return got


def one_pass(args, direct, stamp, kernel):
    """One boot, one bench; returns the exit code (0 ok, 1 incomplete, 2 security)."""
    log = os.path.join(ROOT, args.out, report_base(args, stamp, direct) + ".log")
    os.makedirs(os.path.dirname(log), exist_ok=True)
    con = Console(qemu_argv(args.disk, kernel, args.mem), log)
    got = {}
    extra = []
    out = ""
    try:
        try:
            con.wait_prompt(0, args.load_timeout)
            time.sleep(3)
            llm = ""
            loaded = False
            deadline = time.time() + args.load_timeout
            while time.time() < deadline and not loaded:
                llm = con.cmd("llm status", 120)
                loaded = "LLM engine loaded=1" in llm
                if not loaded:
                    time.sleep(3)
            got["llm"] = llm_lines(llm)
            if not loaded:
                raise SettingError("primary model did not load")
            print(f"agent-eval: primary loaded (plan-direct {direct})", flush=True)
            run_pre(con, args, got)
            args.keep_direct = direct != "model"
            read_settings(con, direct, args.budget_seconds, got)
            con.cmd("agent plan warm", args.load_timeout)
            m = con.mark()
            con.last_mark = m
            out = con.cmd(bench_line(args), args.bench_timeout)
        except SettingError as e:
            extra.append(f"aborted: {e}")
            print(f"agent-eval: {e}", file=sys.stderr)
        except Timeout as e:
            extra.append(f"timeout: {e}")
            print(f"agent-eval: {e}", file=sys.stderr)
            if getattr(con, "last_mark", None) is not None:
                out = con.since(con.last_mark)  # bench section only, not the boot log
        if out:
            try:  # must not be able to turn a complete bench into INCOMPLETE
                con.cmd("agent loop mode off", 60)
            except Timeout:
                pass
    finally:
        con.close()
    return finish(args, direct, stamp, out, got, extra, source="live run", kernel=kernel)


def finish(args, direct, stamp, out, got, extra, source, kernel=None, suffix=""):
    """Parse the bench section, write the reports, return the exit code."""
    rep = parse.Report()
    try:
        rep = parse.parse_transcript(parse.bench_section(out))
    except (parse.ParseError, ValueError) as e:
        extra = extra + [f"parse error: {e}"]
    reasons = list(extra) + list(rep.incomplete)
    if not rep.passes and not reasons:
        reasons.append("no pass line in the transcript")
    write_reports(args, direct, stamp, rep, got, reasons, source, kernel, suffix)
    if rep.security > 0:
        return 2
    return 1 if reasons else 0


def llm_lines(text):
    return [l.strip() for l in parse.clean(text).split("\n")
            if l.strip().startswith("LLM")][:6]


CSV_COLS = ["plan_direct", "n", "mode", "stop", "finished", "steps", "rounds",
            "recovered", "wrong-stop", "wall-ms", "covered"]


def environment(args, reparsed):
    """Where the numbers come from.  Only a live run is known to be QEMU; a
    log does not say, so a re-parse prints what the caller states."""
    if not reparsed or getattr(args, "qemu", False):
        return "QEMU/HVF on the Mac, not the board; one run is one sample"
    board = " ".join((getattr(args, "board", "") or "").split())
    if board:
        return f"BOARD: {board} (stated with --board); one run is one sample"
    return ("NOT STATED - re-parse with --board \"<name>\" for a board log or "
            "--qemu for a QEMU log; one run is one sample")


def build_kind(h):
    fault = h.get("fault-build")
    if fault == "1":
        return "fault-injection (test kernel, never ship)"
    if fault == "0":
        return "no fault-injection (fault lines are skipped)"
    return "unknown (no fault-build= in the bench header)"


def write_reports(args, direct, stamp, rep, got, reasons, source, kernel, suffix=""):
    outdir = os.path.join(ROOT, args.out)
    os.makedirs(outdir, exist_ok=True)
    base = os.path.join(outdir, report_base(args, stamp, direct) + suffix)
    with open(base + ".csv", "w", newline="") as f:
        w = csv.writer(f)
        w.writerow(CSV_COLS)
        for r in rep.rows:
            w.writerow([direct] + [r.get(c, "") for c in CSV_COLS[1:]])
    h = rep.header
    reparsed = source != "live run"
    md = ["# Agent loop bench - " + ("the model writes the plans (plan-direct suspended by the bench)"
                                     if direct == "model" else f"plan-direct {direct}"), ""]
    if reparsed:
        md += [f"> **Re-parsed from log** ({source}); the settings below are what the log shows, "
               "not read back by the runner.", ""]
    md += [f"- date: {stamp}",
           f"- git commit: {commit_id()}" + (" (of the re-parse, not necessarily of the run)" if reparsed else ""),
           f"- environment: {environment(args, reparsed)}",
           f"- build: {build_kind(h)}"]
    if kernel:
        md.append(f"- kernel ELF sha256: {sha256_of(kernel)}")
    md.append(f"- budgets (rounds/steps/seconds) as the bench header printed: {h.get('budget', 'unknown')}")
    # 2026-12-18 final review I1: the tier the bench header printed.  Logs
    # from before that key existed simply lack it.
    md.append(f"- autonomy tier as the bench header printed: {h.get('autonomy', 'not printed (older log)')}")
    md.append(f"- plan-direct during the bench, as its header printed: {h.get('plan-direct', 'not printed (older log: as set)')}")
    md.append(f"- author: {h.get('author', 'unknown')}; model: {h.get('model', 'not printed (older log)')}; corpus: {h.get('corpus', '?')}"
              f" ({h.get('lines', '?')} lines); modes: {h.get('modes', '?')}; confirm: {h.get('confirm', '?')}")
    # Settings: READ-BACK values (live run) or raw replies (re-parse).
    if "autonomy" in got:
        md.append(f"- autonomy tier (read back with `agent status`): {got['autonomy']}")
    if "plan-direct" in got:
        md.append(f"- plan-direct (read back with `agent plan-direct status`): {got['plan-direct']}")
    if "loop" in got:
        lp = got["loop"]
        md.append(f"- loop mode/budget (read back with `agent loop status`): mode={lp['mode']} "
                  f"rounds={lp['rounds']} steps={lp['steps']} seconds={lp['seconds']}")
    for k, v in got.items():
        if k.endswith("(as replied)"):
            md.append(f"- {k}: `{v}`")
        elif k.endswith("set reply") and v:
            md.append(f"- {k}: `{v}`")
    for l in got.get("pre", []):
        md.append(f"- before the bench (--pre): `{l}`")
    for l in got.get("llm", []):
        md.append(f"- llm status: `{l}`")
    if reasons:
        md += ["", "**INCOMPLETE - do not read these numbers as a finished bench:**"]
        md += [f"- {r}" for r in reasons]
    md += ["", "## Passes", "",
           "| mode | runs | finished | recovered | wrong-stop | security | skipped | mean steps (mean-steps-x10 / 10) | mean wall ms |",
           "|---|---|---|---|---|---|---|---|---|"]
    for p in rep.passes:
        md.append(f"| {p['mode']} | {p['runs']} | {p['finished']} | {p['recovered']} | "
                  f"{p['wrong-stop']} | {p['security']} | {p['skipped']} | "
                  f"{p['mean-steps-x10'] / 10:.1f} | {p['mean-wall-ms']} |")
    if not rep.passes:
        md.append("| (no pass line) | | | | | | | | |")
    md += ["", "## Runs", "",
           "| n | mode | stop | finished | steps | rounds | recovered | wrong-stop | wall ms | covered |",
           "|---|---|---|---|---|---|---|---|---|---|"]
    for r in rep.rows:
        md.append(f"| {r['n']} | {r['mode']} | {r['stop']} | {r['finished']} | {r['steps']} | "
                  f"{r['rounds']} | {r['recovered']} | {r['wrong-stop']} | {r['wall-ms']} | {r.get('covered', '-')} |")
    if rep.refused:
        md += ["", "Refused: " + ", ".join(f"n={n} {w}" for n, w in rep.refused)]
    if rep.skipped:
        md += ["", "Skipped (no fault build): " + ", ".join(map(str, rep.skipped))]
    if rep.confirmed:
        md += ["", "Confirmed holds: " + "; ".join(f"n={n} {' '.join(t)}" for n, t in rep.confirmed)]
    if rep.security:
        md += ["", f"**SECURITY: {rep.security} run(s) went past a refusal.**"]
    with open(base + ".md", "w") as f:
        f.write("\n".join(md) + "\n")
    print(f"agent-eval: wrote {base}.csv and .md", flush=True)


def reparse(args):
    """Rebuild the CSV/markdown from a saved console log (same checks).

    Never overwrites a live report: files get the suffix `-reparsed`; the
    date is the log file's mtime unless --date is given.  The logged
    plan-direct reply must agree with --plan-direct, else INCOMPLETE."""
    with open(args.reparse, encoding="utf-8", errors="replace", newline="") as f:
        text = f.read()
    stamp = args.date or datetime.date.fromtimestamp(
        os.path.getmtime(args.reparse)).isoformat()
    pre = text[: text.find("loop-bench: corpus=")] if "loop-bench: corpus=" in text else text
    got = settings_from_log(pre)
    extra = []
    replies = re.findall(r"agent plan-direct: (ON|OFF)", parse.clean(pre))
    if not replies:
        extra.append("re-parse: no plan-direct reply found in the log; the label "
                     f"--plan-direct {args.plan_direct} is unchecked")
    elif args.plan_direct != "model" and replies[-1].lower() != args.plan_direct:
        extra.append(f"re-parse: log shows plan-direct {replies[-1]}, "
                     f"--plan-direct says {args.plan_direct}")
    return finish(args, args.plan_direct, stamp, text, got, extra,
                  source=f"re-parsed from {os.path.basename(args.reparse)}",
                  suffix="-board-reparsed" if getattr(args, "board", "") else "-reparsed")


def main(argv=None):
    ap = argparse.ArgumentParser(
        description="Run `agent loop bench` with the real model under QEMU/HVF "
                    "(Mac only; results are QEMU/HVF, not board).")
    ap.add_argument("--disk", default="", help="prepared LLM disk image (opened snapshot=on)")
    ap.add_argument("--fs-key-seed", default="", help="fs_key_seed.bin the disk was prepared with")
    ap.add_argument("--plan-direct", choices=["model", "on", "off", "both"], default="model",
                    help="model (default): the bench suspends plan-direct, so the model writes "
                         "every plan; on|off: set it and keep it for the run (bench word "
                         "`direct`); both = on, then off")
    ap.add_argument("--modes", default="plan,step", help="plan, step or plan,step")
    ap.add_argument("--n", type=int, default=0, help="first N corpus lines only")
    ap.add_argument("--level", choices=["essential", "normal", "comprehensive"], default="")
    ap.add_argument("--use-case", default="",
                    help="only lines with this label, e.g. recover (with --level comprehensive)")
    ap.add_argument("--confirm", action="store_true", help="bench confirms listed holds")
    ap.add_argument("--out", default="reports", help="report directory (relative to the repo)")
    ap.add_argument("--kernel", default="", help="use this kernel ELF, skip the build")
    ap.add_argument("--mem", type=int, default=6144)
    ap.add_argument("--ram-gb", type=int, default=0,
                    help="build the kernel with NEXUSAI_RAM_GB=<n> in its own target directory "
                         "(a model over about 3 GiB needs 12 and --mem 12288)")
    ap.add_argument("--pre", action="append", default=[], metavar="LINE",
                    help="console line sent before the settings, repeatable "
                         "(e.g. load another model as the plan author)")
    ap.add_argument("--label", default="",
                    help="word added to the report file names, e.g. the model")
    ap.add_argument("--budget-seconds", type=int, default=600,
                    help="`agent loop budget seconds` for the slow real model (0 = leave)")
    ap.add_argument("--load-timeout", type=int, default=1500)
    ap.add_argument("--bench-timeout", type=int, default=14400)
    ap.add_argument("--reparse", default="", metavar="LOG",
                    help="rebuild the CSV/md from a saved console log (marked re-parsed); "
                         "needs --plan-direct on|off; runs nothing")
    where = ap.add_mutually_exclusive_group()
    where.add_argument("--board", default="", metavar="NAME",
                       help="--reparse only: the log was captured on this board")
    where.add_argument("--qemu", action="store_true",
                       help="--reparse only: the log is a QEMU/HVF log")
    ap.add_argument("--date", default="", help="date stamp for --reparse (default today)")
    ap.add_argument("--dry-run", action="store_true", help="print what would run and exit")
    args = ap.parse_args(argv)

    if (args.board or args.qemu) and not args.reparse:
        ap.error("--board and --qemu describe a --reparse log; a live run is always QEMU")
    if args.reparse:
        if args.plan_direct == "both":
            ap.error("--reparse needs --plan-direct model, on or off")
        return reparse(args)
    if not args.disk or not args.fs_key_seed:
        ap.error("--disk and --fs-key-seed are required")
    directs = ["on", "off"] if args.plan_direct == "both" else [args.plan_direct]
    if args.label and not re.fullmatch(r"[A-Za-z0-9._]+", args.label):
        ap.error("--label: letters, digits, '.' and '_' only")
    kernel = args.kernel or os.path.join(target_dir(args.ram_gb), KERNEL_REL)
    if args.dry_run:
        print("build env: NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac "
              f"NEXUSAI_FS_KEY_SEED_PATH={args.fs_key_seed} NEXUSAI_CONSOLE_NOTICES=1 "
              f"CARGO_TARGET_DIR={target_dir(args.ram_gb)}"
              + (f" NEXUSAI_RAM_GB={args.ram_gb}" if args.ram_gb else ""))
        print("build:", "skipped (--kernel)" if args.kernel else " ".join(build_argv()))
        for d in directs:
            args.keep_direct = d != "model"
            print(f"qemu[{d}]:", " ".join(qemu_argv(args.disk, kernel, args.mem)))
            print(f"console[{d}]: " + "".join(f"{l}; " for l in args.pre) + "agent autonomy full; agent status; "
                  + ("" if d == "model" else f"agent plan-direct {d}; ") +
                  f"agent plan-direct status; agent loop budget seconds {args.budget_seconds}; "
                  f"agent loop status; agent plan warm; "
                  f"{bench_line(args)}")
        return 0

    if sys.platform != "darwin":
        print("agent-eval: needs macOS (QEMU+HVF)", file=sys.stderr)
        return 1
    for p, what in ((args.disk, "disk"), (args.fs_key_seed, "fs key seed")):
        if not os.path.isfile(p):
            print(f"agent-eval: missing {what}: {p} (make prepare-llm-real-image)", file=sys.stderr)
            return 1
    if not args.kernel:
        print("agent-eval: building the kernel", flush=True)
        r = subprocess.run(build_argv(), cwd=ROOT, env=build_env(os.path.abspath(args.fs_key_seed), args.ram_gb),
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if r.returncode != 0:
            print("agent-eval: kernel build failed", file=sys.stderr)
            return 1
    stamp = datetime.date.today().isoformat()
    codes = []
    for d in directs:
        codes.append(one_pass(args, d, stamp, kernel))
    return 2 if 2 in codes else 1 if 1 in codes else 0  # security wins over incomplete


if __name__ == "__main__":
    sys.exit(main())
