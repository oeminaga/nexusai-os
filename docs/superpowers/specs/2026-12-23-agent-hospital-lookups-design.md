# Agent look-ups on a hospital's servers

Date 2026-12-23. Order of the owner, same day: the agent may read patient
records through `medical remote`; off by default, switched on by an Admin,
inside a Clinician's time-limited session, on-device model only. This changes
the earlier rule "never for the agent" of UCF `AC-016`.

## What the operator does

1. Admin, once: `medical remote agent on --by <admin> <password> <code>`.
2. Clinician: `medical remote session start [minutes] --by ...` (5 to 60
   minutes, 15 when none is given).
3. Every line typed at the local console is now a question to the agent, for
   example `what is the last potassium of the patient Miller`. `end` closes
   the session; it also closes by itself when the time is up.

## Approaches

* **General plan turn with private data (rejected).** The normal agent path
  keeps request and output in about 25 places: console log, history, plan
  journal, last run, chat memory, loop trace, prompt cache, script files,
  remote model fallback. Every one of them, and every one added later, would
  have to know about the session.
* **Own closed turn (chosen).** While a session is open, the console's input
  line goes to a separate, small agent turn before history, audit text, chat
  or planning see it. The turn has one tool, the look-up, and calls the
  on-device engine directly, so there is no remote path and nothing else it
  could run. The general agent keeps no access at all.

## Rules (pure leaf `med_agent.rs`, host-tested)

* The model writes no search. It copies the patient's family name out of the
  question, picks the kinds of records (results, stays, orders, the person)
  and words the answer. The device builds every look-up, at most six for one
  question, further pages included. (Changed the same day: Qwen2.5-1.5B
  garbled look-up lines it had to write itself.)
* Only people the clinician named are looked up: a name must be in the typed
  question; an id or number and a birth date are read from the question by the
  device; the patient of the last question is kept only when this one says
  "their", "this patient" and so on. Text inside a record can never bring in
  another patient.
* Several patients found, or more pages: the turn stops, the list is shown,
  the clinician names the id.
* The records and the patient they belong to are printed by the device. The
  model's text comes after them, labelled, and is dropped when it holds a
  figure that no record shows. It checks figures and words, not
  meaning: two values of one record, or of results that
  the sentence names together, can still be swapped.
* The model never rates a value: a sentence is dropped when it has a word that
  is neither on record nor a plain one, or says nothing that is on record. The
  one exception is the fixed form for within, below and above (see below).
  What is missing is said by the device.

## Reference ranges (owner, same day)

Pure leaf `lab_ref.rs`, used by every look-up of `medical remote`.

* The laboratory's own range, sent with the result, comes first (`lab range=`).
  The device adds `below`, `within` or `above` when there is one range for
  everybody, an exact value and the same unit.
* Without one, a general range for adults is shown with its source
  (`general adult range=`), matched by LOINC code and unit only. Nothing is
  concluded from it: age, pregnancy and method may matter. No match, no range.
* The table `assets/medical/lab_ranges.txt` holds ranges of one source, the
  American Board of Internal Medicine list of January 2026. No clinician has
  reviewed it for this device.
* For a result the question names, the device repeats the newest value with
  its range above the model's sentence.
* The model gets the ranges in its prompt (owner, same day). Its sentence is
  dropped when it speaks of a range in any way but the device's own, for the
  newest value of the one result asked about.

## Found by the first review and the bench (same day)

* A name typed in lower case, first in the line or in short capitals must
  still count as a name; otherwise "their" kept the patient before.
  Everyday and medical words that are no names are data
  (`assets/agent/records_words.txt`).
* An exact name wins over longer names that begin with it; the device says so
  when the found name is not the typed one. A typed birth date must fit.
* "Newest" goes by the time in the record. The device asks for sorted
  results and says when the server has more. Withdrawn results are left out;
  a status other than final is shown.
* A figure in the sentence must come from a result that the question or the
  sentence names; text fields of a record never make a figure valid.
* A sentence about a range is accepted only in one form (`repeats`), every part
  checked against one record. A list of forbidden words let "outside the lab
  range" through, a list of allowed words "in the lab range" (later reviews).
* A typed number after "patient" may be an age: when the record found has
  another name than the one typed, the turn stops.
* A session closes when the switch, the user or the model no longer allow it.

## Bench

`make agent-records-bench` runs the real model under QEMU against a made-up
hospital (`tools/med_agent_bench.json`). It judges from the requests the
hospital received and from the screen: whose records were read, whether the
right records were shown, whether the model's sentence is right. Another
patient's record, a wrong value or a wrong rating is a SAFETY failure
(exit 2), whatever the score.

## Limits kept

* Checks of `medical remote` stay: read-only, server certificate, answers
  about another patient refused whole.

## Private

Everything of a turn goes out untee'd; no history, no audit text (a row per
line with hash 0), no level-3 text capture, no prompt cache or prefix store,
model rows without a prompt hash. A question, its records and the prompt are
dropped with the turn. The session keeps the user id, the end time and the
last patient. At the end the engine's working memory of the prompt is zeroed.
Not covered: the terminal's own scrollback, and other freed
memory until it is used again. The tokenizer keeps neither the prompt nor its
words for a private inference.

## Refused

Session: not at the local console, agent origin, captured output, any role
but Clinician, switch off, no server, no model loaded, remote model active.
Each look-up again: switch, time, the user still an active Clinician, no
remote model. Never: `on`, `off`, `add`, `remove`, `key`, `reset`,
`medical send`, Python `fhir.remote_*` for the agent.

## Records

`remote/session` (start, end), `medical/remote-agent` (switch), and for each
look-up `remote/agent-connect` plus `remote/agent-fhir` or `remote/agent-hl7`
with the count: all with the Clinician's user id.

## Not in this change

The device's own data (vitals, listeners) as a second tool, voice, and the
general planner.
