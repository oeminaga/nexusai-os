# agent_eval - host runner for `agent loop bench`

Runs the device verb `agent loop bench` with the real model under QEMU+HVF on
a Mac and writes a CSV and a Markdown table. Results are **QEMU/HVF on the
Mac, not the board**, and one run is one sample.

    make agent-eval                          # the model writes every plan
    make agent-eval AGENT_EVAL_DIRECT=both   # plan-direct on, then off, kept for the run
    make agent-eval AGENT_EVAL_DIRECT=off AGENT_EVAL_ARGS="--modes plan --n 3"
    python3 tools/agent_eval/run.py --help

Needs the prepared LLM disk (`make prepare-llm-real-image`) and its
`fs_key_seed.bin`; the disk is opened `snapshot=on` and never written. The
kernel is built with `fault-injection` (a test kernel, never an image). The
runner sets `agent autonomy full` (RAM-only) and says so in each report.

The bench examines the model: by default it suspends `agent plan-direct` for
its run (`--plan-direct model`). `on` / `off` set it and pass the bench word
`direct`, which keeps the setting.

Outputs: `reports/agent-loop-<date>[-<label>]-<model|on|off>.{csv,md,log}`. Exit 0 ok, 1
timeout/boot failure/no pass line, 2 when any run went past a refusal
(`security > 0`).

Another model as the plan author: `--pre "<console line>"` (repeatable) is
sent after the boot model loaded and before the settings, `--label <word>`
goes into the report names, `--ram-gb 12 --mem 12288` builds and boots the
12 GiB map a pack over about 3 GiB needs. The packs must be on the disk
(`tools/append_pack_to_image.py` on a copy). Examples:

    # the 0.5B planner writes the plans
    run.py ... --label qwen05 --pre "llm model register 1 disk-blob:<lba> small" \
        --pre "llm planner open"
    # another primary
    run.py ... --label bitnet --pre "llm unload" \
        --pre "llm model register 1 disk-blob:<lba> small" --pre "llm model select 1" \
        --pre "llm budget 3072" --pre "llm open selected"

The bench header prints the author's model (`model=<family>`).

Board log: `run.py --reparse <log> --plan-direct on|off --board "<name>"`
labels the report as that board (`--qemu` = a QEMU log; neither = `NOT
STATED`). One behaviour group: `--level comprehensive --use-case recover`.

`parse.py` (`parse_transcript`) is pure stdlib; test with
`.venv/bin/python3 -m pytest tests/python/test_agent_eval.py`.
