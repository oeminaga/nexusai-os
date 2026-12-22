# agent_eval - host runner for `agent loop bench`

Runs the device verb `agent loop bench` with the real model under QEMU+HVF on
a Mac and writes a CSV and a Markdown table. Results are **QEMU/HVF on the
Mac, not the board**, and one run is one sample.

    make agent-eval                          # both plan-direct values
    make agent-eval AGENT_EVAL_DIRECT=off AGENT_EVAL_ARGS="--modes plan --n 3"
    python3 tools/agent_eval/run.py --help

Needs the prepared LLM disk (`make prepare-llm-real-image`) and its
`fs_key_seed.bin`; the disk is opened `snapshot=on` and never written. The
kernel is built with `fault-injection` (a test kernel, never an image). The
runner sets `agent autonomy full` (RAM-only) and says so in each report.

Outputs: `reports/agent-loop-<date>-<on|off>.{csv,md,log}`. Exit 0 ok, 1
timeout/boot failure/no pass line, 2 when any run went past a refusal
(`security > 0`).

Board log: `run.py --reparse <log> --plan-direct on|off --board "<name>"`
labels the report as that board (`--qemu` = a QEMU log; neither = `NOT
STATED`). One behaviour group: `--level comprehensive --use-case recover`.

`parse.py` (`parse_transcript`) is pure stdlib; test with
`.venv/bin/python3 -m pytest tests/python/test_agent_eval.py`.
