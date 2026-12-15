# Answer policy: did-you-mean + answer confidence (2026-12-01)

## Why
Board, 2026-12-01: `ehat is porsatte cancer?` got a fluent invented answer
from the on-device Qwen2.5-1.5B ("a type of lung cancer", a made-up drug).
The misspelling fed the invention, and nothing checked the answer.  On a
device whose default posture is clinical-adjacent, a confident wrong
medical answer is a safety problem.

## Goals
- Catch misspelled question words before any route answers; offer the fix,
  never apply it silently (a silent fix can land on the wrong disease).
- Rate every on-device chat answer by the model's own token probabilities
  and warn when it is low.
- Thresholds and word lists are data, calibrated on the board.

## Non-goals
- Making the 1.5B know more medicine (needs a reference corpus or a larger
  model; RAG grounding is the follow-up).
- Hiding streamed text: answers stream as they decode, so the verdict
  follows the text as a warning.

## Approaches considered
1. **Policy checks around the model (chosen):** did-you-mean from the
   model's own vocabulary + token-probability confidence.  No corpus, no
   license, measurable on the Mac.
2. Ask-twice self-consistency: doubles answer time; later option.
3. Grounding via RAG over a curated medical corpus: needs content
   ownership decided first; follow-up.

## Design
- `src/kernel/answer_policy.rs` (pure leaf, `tests/answer_policy_tests.rs`):
  policy parser, typo distance (OSA in half edits; neighbour-key slips and
  swaps cost half, a changed first letter costs extra), `Lexicon`,
  `check_prompt`/`apply`, `ConfidenceStats`/`verdict`, `token_prob_milli`.
- Dictionary = whole-word pieces of the loaded model's vocabulary
  (`llm_engine::for_each_vocab_word`; token id = frequency rank) +
  `assets/answer_policy_words.txt` (clinical terms the vocabulary splits).
- Thresholds: `assets/answer_policy.conf` (not under `.agents/nexusai/`,
  which would stale the KV seed).
- Engine: `sample_or_argmax` adds each picked token's probability to an
  armed tally (`answer_confidence_arm/take`).
- Console: `handle_console_chat` holds a turn with unknown words and prints
  `did you mean: …`; `y` asks the corrected text, `n` the original,
  anything else is a new request.  After a local answer, a LOW CONFIDENCE
  warning when the verdict is low, then the `answer_notice` line.
  `llm status` prints `LLM answer_conf …` for calibration.

## Left open
- Threshold values are design values; calibrate from `llm status` on the
  board over a question set.
- Remote answers are not rated (no token probabilities).
