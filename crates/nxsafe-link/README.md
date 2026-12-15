# nxsafe-link

Wire format and link state machine shared by the NexusAI host and the ICU
monitor's safety MCU. Reference: `docs/architecture/safety-link-protocol.md`.

## Clinical values are unsigned design values

`safety_signals.json` carries a `clinical` block (alarm limits, delays,
arming rules). These numbers are **engineering placeholders with no clinical
sign-off**: `CLINICAL_SIGNOFF` in the generated table is `false`, and only the
project owner may ever change that, after a documented clinical review.
Clinical review and sign-off of any value you use are yours to do.

The table is append-only: indices are wire protocol. See
`tools/gen_safety_signal_table.py` and `make lint-safety-table`.
