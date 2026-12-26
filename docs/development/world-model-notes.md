# How the agent world model was built

Notes from 2026-12-01 to 2026-12-26, for engineers who continue the work. How
to use it is in [the guide](../architecture/agent-world-model.md).

## The problem

The agent writes a plan as a list of device commands. It did not know the
device's state, so it could plan to open a model when none was selected, or run
a step its autonomy level refuses. Such a plan failed half-way through.

The idea: **try the plan on a model of the device first, then decide.** The
operator sees what would not work before the first step runs.

## How a plan is tested before it runs

1. Read the device's state as a short list of facts, such as `net.link=up`.
2. Go through the plan on a copy of those facts. Each tool states what it needs
   and what it changes, so step 3 is checked against what steps 1 and 2 leave
   behind.
3. Report the steps that cannot work. Hold the plan for a typed `yes` if a step
   cannot be undone or usually fails.
4. Run the plan, read the state again, and report every change that was promised
   and did not happen.

Example: the text index is empty and the agent plans to search it
(`rag_query`). The check says `FAIL needs rag.chunks >= 1 (now 0)`. If the plan
builds the index first (`rag_build`), the same search is `unchecked` instead:
the build may have filled the index, and how far is not known in advance.

## What we built, in order

| Date | Step |
|---|---|
| 12-01, 12-02 | Design; facts; what each tool needs and changes; the plan check; the comparison after a run |
| 12-02 | A log row per tool run, and a QEMU generator that runs random tools in random states to fill it |
| 12-02 | A check of the hand-written tool statements against those rows |
| 12-02 | Success estimate from counts; the typed `yes`; facts in the planner's prompt |
| 12-02, 12-03 | Trained models compared: logistic regression, LightGBM, a small neural network |
| 12-24 | Finished: every shipped tool states its effects, the autonomy level is part of the check, decisions are audited, estimate recalibrated |
| 12-26 | Recording of medical-device behaviour, and a model built from it |

## Decisions, and why

- **Rules first, statistics second.** Rules need no data and can say why a step
  fails. They also produce the log the statistics need.
- **Only a rule may refuse a plan, and only if the operator switched that on.**
  The estimate may only ask. A learned veto also stops steps that would have
  worked, and cannot explain itself.
- **Unknown is not a failure.** If a source cannot be read, the step is
  `unchecked`.
- **No trained model ships.** The best one was 0.0002 (Brier score) ahead of
  plain counts, and it was the one that ignored the device's state.
  [Numbers](../evidence/2026-12-24-agent-world-model-lightgbm.md).
- **The device never changes its own model.** New counts arrive with a new
  signed image, after a person has read the difference.
- **No patient data.** Facts are yes/no, fixed words and counts. The alarm path
  does not read the model.

## What went wrong, and what it taught us

- **The data taught the wrong lesson.** The first counts said `llm open` almost
  never works. The QEMU guest had no model to open. Refused steps, and failures
  a rule had predicted, are no longer counted.
- **Commands failed without saying so.** Some printed an error and reported
  success, which made their rows wrong. A test now runs every tool in a failing
  way.
- **One column was missing.** In about 23 % of rows more autonomy seemed to
  lower success. Typed commands and plan steps follow different rules, and the
  row did not say which it was. It does now.
- **A better score can come from a fault in the data.** LightGBM led clearly
  until three such faults were fixed. Then the lead was gone.
- **The check must judge the command that will run.** Another spelling of a tool
  name passed the hold for steps that cannot be undone. Names are now resolved
  first.

## Medical devices: a second model, about the OS

The rows above are written when the agent runs a tool. They do not show how the
OS behaves when a sensor goes silent or a scanner sends images. A separate
recorder does (`agent world devices on`), and `tools/device_model.py` turns its
rows into a model:

- how often one state follows another, and how long it lasted;
- for each combination of connected devices: the longest pause of the service
  loop, the memory in use, and the items received per minute.

`check` compares a new log with that model and lists changes, states and pauses
it has not seen. Counts again, for the same reasons.

This model is a tool for engineers. **It is not used on the device**: no plan
check, alarm or display reads it. It is not about patients. Commands and limits
are in [the guide](../architecture/agent-world-model.md#medical-device-behaviour).

## What is still open

1. Nothing has run on a board. All counts come from QEMU.
2. Record devices on a board, over days and with real peers. The test runs give
   a handful of rows per state; the tool marks a figure below 20 as `few`.
3. Recalibrate the success counts on board logs.
4. Decide, with that data, whether device states should become facts for the
   plan check, for example "do not restart while a scanner is sending".
5. Skills and workflows started by name still skip the plan check.
