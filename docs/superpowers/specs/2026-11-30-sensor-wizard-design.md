# Sensor wizard and AI template edits — design draft

Date: 2026-11-30. Status: DRAFT for owner review. Nothing here is built.

## Goal

1. A user can change a monitor template in their own words, with the model
   helping when the fixed word list does not understand the wish.
2. A user can connect a sensor to a monitor template by following a
   step-by-step wizard, on the console or on screen.

## Fixed rules (not open for the model to change)

- Display only. A user-connected sensor never raises an alarm and never
  feeds a limit check. The footer stays `NOT FOR PRIMARY MONITORING`.
- Every reading from a user-connected sensor is tagged `UNVERIFIED SOURCE`
  on screen and in exports. This needs a third origin beside `Sim` and
  `Device` in `vitals_bus` (`Device` stays reserved for the safety MCU).
- The model never writes wiring or connection text. Wrong wiring advice on a
  medical device is not an acceptable failure. Steps come from reviewed data.
- The model never writes a template directly. It proposes edit operations;
  the existing open-time checks (unknown signal, widened limit, missing alarm
  bar, overflow) decide.
- Binding a sensor is a configuration change: audited, human-only (no agent
  access), needs ModifyConfig, header buses stay operator-enabled.

## Part 1 — AI template edits

Flow for `monitor <template> <wish>`:

1. Word list first (`medical_intent`, as today). Instant, no model.
2. If the word list leaves words unexplained and a model is loaded, the model
   gets the wish, the template's current signals and the catalog's signal
   ids, and must answer with edit operations only
   (`add <id>`, `remove <id>`, `size <id> s|m|l`, `move <id> <slot>`).
3. Parse strictly; drop any operation naming an id outside the catalog.
4. Show the operations and ask `apply? yes/no` before opening the screen.
5. Open through the normal checks. A refusal is printed with its code.

The prompt is data under `.agents/nexusai/prompts/` (KV seed re-bake needed).
Before it is turned on: a host eval of about 30 sample wishes on the 1.5B and
the Coder-1.5B. Off by default until the eval result is accepted.

## Part 2 — Sensor wizard

### Templates are the frontends (owner, 2026-11-30)

A template never talks to a sensor. Each widget names an input
(`vital src=spo2`, `wave src=pleth`) and reads that input from `vitals_bus`.
Today the simulator is the only publisher. A sensor is a second publisher of
the same input ids, so no template has to change to show real data, and one
sensor serves every template that names its inputs.

The wizard therefore starts from the template:

- `monitor <template> sources` lists every input the template names and what
  feeds it: `spo2 <- simulator`, `pleth <- (nothing)`, `hr <- usb_pulse_ox`.
- The wizard offers, per unfed input, the guides whose `signals` list can
  feed it. One sensor may fill several inputs in one pass.
- An input with no source keeps showing `---` and `NO SIGNAL`, as today.
- A simulator and a sensor never feed the same input on the same bed at the
  same time; binding a sensor to an input stops the simulator for that input.

### Connection guides (data)

One file per supported sensor under `.agents/nexusai/medical/sources/`:

```
id:        usb_pulse_ox_x
transport: usb-serial | i2c | spi | ieee11073
signals:   [spo2, pr, pleth]          # catalog ids it can feed
steps:                                # shown one at a time
  - text: "Plug the sensor into the blue USB port."
    check: usb_present vid=.. pid=..  # machine check, optional
  - text: "Put the clip on a finger."
    check: reading_in_range spo2 50..100
decoder:   <name of the built-in decoder>
```

Guides are drafted with AI at development time, then reviewed and signed off
by the owner like the alarm limits were. A sensor with no guide cannot be
connected.

### The wizard

Started by `vitals source add` or by a question such as "how to connect
sensors to monitor" (the question that began this work).

1. Choose the template (or use the one that is open); show its inputs and
   which have no source.
2. Choose the sensor for an unfed input: list the guides that can feed it;
   the model may pick one from the user's words, the user confirms.
3. Walk the steps. Each step shows its text and waits; when the step has a
   machine check, the wizard runs it and says pass or fail with the reason.
4. Show the live value for a few seconds and ask the user to confirm it
   looks right.
5. Save the binding, write the audit row, open the template.

Two front ends over one pure state machine: the console guided flow and an
NXUI window. "Designed by AI" applies to the window layout only: it is
generated once, validated by the NXUI parser, and kept as a template file.

Other verbs: `vitals source list`, `vitals source remove <id>`,
`vitals source test <id>`.

### What the model does and does not do

| Task | Model | Reviewed data |
|---|---|---|
| Pick a guide from the user's words | yes, user confirms | |
| Step text, wiring, pin names | | yes |
| Machine checks, decoders | | yes (code) |
| Wizard window layout | drafted once | then fixed |
| Edit operations for a template | proposes | checks decide |

## Build order

1. Third origin + `UNVERIFIED SOURCE` tag + no-alarm rule, with host tests.
2. Guide format, parser, wizard state machine (pure, host-tested).
3. Console wizard with one simulated "sensor" so QEMU can test the flow.
4. First real sensor (owner chooses) — board work.
5. NXUI wizard window.
6. Part 1 model edits, after the eval.

## Open decisions for the owner

- First real sensor: an IEEE 11073 device, a USB pulse oximeter, or an I2C
  sensor on the header.
- Is display-only with the `UNVERIFIED SOURCE` tag acceptable as the product
  position, and who records it in the intended-use statement and the ISO
  14971 hazard list before step 4.
- May the wizard run for any signed-in user, or for the operator role only.
