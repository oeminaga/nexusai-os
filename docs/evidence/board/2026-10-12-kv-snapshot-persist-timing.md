# KV-snapshot persistence timing — board verification (pending)

Run on the Orange Pi 5B with the LLM image:

1. `agent plan warm` (cold boot, no persisted file) — record elapsed time.
2. Reboot.
3. `agent plan warm` again — expect the "restored from disk" console line
   and elapsed time close to zero (no forward pass).
4. `agent plan bench` — confirm bench results are unchanged from the
   pre-persistence baseline (routed-out / missing-tools counts).

Fill in actual timings here once run; this file is a placeholder for that
evidence, not a substitute for running it.
