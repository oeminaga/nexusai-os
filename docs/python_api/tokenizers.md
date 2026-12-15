# `tokenizers` — HuggingFace-style text tokenizer shim for the device-side VM

- **Source:** `micropython_port/tokenizers.py`
- **Import:** `import tokenizers`
- **Native FFI:** none — pure Python
- **Category:** Scientific & ML

## Overview

A lightweight, dependency-free re-implementation of the HuggingFace `tokenizers`
API surface (`Tokenizer`, model classes, `Encoding`, plus `normalizers`,
`pre_tokenizers`, `processors`, `decoders`, `trainers` namespace classes),
written for the bare-metal MicroPython VM. It bridges to no kernel service:
tokenizers are built in RAM from caller-supplied vocab dicts and are intended
to pair with the on-device LLM runtime's `llm_tokenizer` path or with
application-managed vocab tables. Written under MicroPython constraints (no
`@property`, no `set()`, no `collections`, no networking). Several areas are
deliberately partial: BPE performs no merge operations, Unicode normalization
is pass-through, post-processors only report special-token counts, and all
file/network persistence (`save`, `from_file`, `from_pretrained`, `train`)
raises `NotImplementedError` because bare-metal NexusAI OS has neither file
I/O nor network access from this shim.

## Constants and module variables

None. The module's only module-level bindings are private built-in aliases
(`_bstr`, `_blist`, …) used to dodge MicroPython global lookups; they are not
part of the public API.

## Functions

None — the module exposes only classes.

## Classes

### `AddedToken(content, single_word=False, lstrip=False, rstrip=False, normalized=True, special=False)`

Metadata wrapper for a token added to a tokenizer outside its core vocab,
mirroring HF `AddedToken`.

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `content` | str | — | The token string. Coerced via `str()`. |
| `single_word` | bool | `False` | HF flag; stored only, not acted on by this shim. |
| `lstrip` | bool | `False` | HF flag; stored only. |
| `rstrip` | bool | `False` | HF flag; stored only. |
| `normalized` | bool | `True` | HF flag; stored only. |
| `special` | bool | `False` | Mark as a special token; stored only. |

No public methods other than dunders: `__repr__` → `AddedToken("<content>")`,
`__str__` → the content string.

### `Encoding(ids=None, tokens=None, type_ids=None, attention_mask=None, offsets=None)`

Result object returned by `Tokenizer.encode` / `encode_batch`.

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `ids` | list | `[]` | Token id list. |
| `tokens` | list | `[]` | Token string list, parallel to `ids`. |
| `type_ids` | list | `[0] * len(ids)` | Segment ids (HF convention; always 0 here). |
| `attention_mask` | list | `[1] * len(ids)` | 1 per real token; 0 for padding added by `pad()`. |
| `offsets` | list | `[(0, 0)] * len(ids)` | `(start, end)` char offsets into the source string. |

Public attributes also include `special_tokens_mask`, always initialized to
all zeros. MicroPython note: exposed as plain attributes, not `@property`
(the shim avoids property decorators by design).

#### `__len__()`
- **Signature:** `__len__()`
- **Parameters:** none.
- **Returns:** `int` — number of ids.
- **Errors:** none.

#### `char_to_token(char_pos, sequence_index=0)`
- **Signature:** `char_to_token(char_pos, sequence_index=0)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `char_pos` | int | — | Character offset into the source text. | | `sequence_index` | int | `0` | HF pair-selector; accepted but ignored (single sequence only). |
- **Returns:** `int` token index whose offset range contains `char_pos`, else `None`.
- **Errors:** none.

#### `token_to_chars(token_index)`
- **Signature:** `token_to_chars(token_index)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `token_index` | int | — | Index into the encoding. |
- **Returns:** `(start, end)` tuple from `offsets`, or `None` if out of range.
- **Errors:** none.

#### `pad(length, pad_id=0, pad_token='[PAD]', direction='right')`
- **Signature:** `pad(length, pad_id=0, pad_token='[PAD]', direction='right')`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `length` | int | — | Target total token count; no-op if already ≥ `length`. | | `pad_id` | int | `0` | Id used for padding entries. | | `pad_token` | str | `'[PAD]'` | Token string used for padding entries. | | `direction` | str | `'right'` | `'right'` appends; anything else prepends. |
- **Returns:** `None` — mutates the encoding in place.
- **Errors:** none. Padded entries get `type_ids`/`attention_mask` 0 and offset `(0, 0)`; `special_tokens_mask` is not extended.

#### `truncate(max_length, stride=0, direction='right')`
- **Signature:** `truncate(max_length, stride=0, direction='right')`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `max_length` | int | — | Maximum token count; no-op if already ≤ `max_length`. | | `stride` | int | `0` | HF overflow stride; accepted but ignored. | | `direction` | str | `'right'` | `'right'` keeps the first `max_length`; anything else keeps the last. |
- **Returns:** `None` — mutates the encoding in place.
- **Errors:** none.

### `BPE(vocab=None, merges=None, **kwargs)`

HF-style BPE model class. **Partial implementation:** the merge list is stored
but never applied — `_tokenize` falls back to whitespace splitting inherited
from the internal `_BaseModel`.

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `vocab` | dict | `None` | Token→id mapping; copied when given. |
| `merges` | list | `None` | Merge pairs; stored, unused by tokenization. |
| `**kwargs` | — | — | Swallowed for HF API compatibility. |

Inherited public methods (from `_BaseModel`): `token_to_id(token)` → id or
`None`; `id_to_token(id)` → token or `None`; `get_vocab()` → dict copy;
`get_vocab_size()` → int.

### `WordPiece(vocab=None, unk_token='[UNK]', continuing_subword_prefix='##', **kwargs)`

WordPiece model with a real greedy left-to-right longest-match subword
splitter.

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `vocab` | dict | `None` | Token→id mapping (must include `unk_token` and `prefix`-joined pieces). |
| `unk_token` | str | `'[UNK]'` | Emitted as the whole word's single token when no piece matches. |
| `continuing_subword_prefix` | str | `'##'` | Prefix prepended to non-initial subwords during matching. |
| `**kwargs` | — | — | Swallowed for HF API compatibility. |

Inherited public methods: `token_to_id`, `id_to_token`, `get_vocab`,
`get_vocab_size` (same contract as `BPE`).

### `WordLevel(vocab=None, unk_token='[UNK]', **kwargs)`

Whitespace-word lookup model: every word must exist in `vocab` (via the base
fallback tokenizer); there is no subword splitting and no `[UNK]` substitution
performed by `_tokenize` itself — unknown words simply get no id at the
`Tokenizer.encode` layer, which then dynamically registers them.

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `vocab` | dict | `None` | Token→id mapping; copied when given. |
| `unk_token` | str | `'[UNK]'` | Stored; not used by the base tokenizer. |
| `**kwargs` | — | — | Swallowed for HF API compatibility. |

Inherited public methods: `token_to_id`, `id_to_token`, `get_vocab`,
`get_vocab_size`.

### `Unigram(vocab=None, unk_id=0, **kwargs)`

Unigram model shell. **Partial implementation:** stores `unk_id` and indexes
the vocab, but tokenization falls back to whitespace splitting.

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `vocab` | iterable | `None` | Sequence of `(token, score)` pairs; ids are assigned sequentially by enumeration order (scores discarded). |
| `unk_id` | int | `0` | Stored; unused by the fallback tokenizer. |
| `**kwargs` | — | — | Swallowed for HF API compatibility. |

Inherited public methods: `token_to_id`, `id_to_token`, `get_vocab`,
`get_vocab_size`.

### `normalizers` (namespace class)

HF-style namespace whose attributes are the normalizer classes below. Usage:
`tokenizers.normalizers.Lowercase()`. Instances are callable (`__call__`
delegates to `normalize_str`).

| Attribute | Class | Behavior |
| --- | --- | --- |
| `NFC` | `_NFC` | **STUB** — pass-through; Unicode NFC unavailable on the VM. |
| `NFD` | `_NFD` | **STUB** — pass-through. |
| `NFKC` | `_NFKC` | **STUB** — pass-through. |
| `NFKD` | `_NFKD` | **STUB** — pass-through. |
| `Lowercase` | `_Lowercase` | `text.lower()`. |
| `Uppercase` | `_Uppercase` | `text.upper()`. |
| `Strip` | `_Strip` | Ctor `Strip(left=True, right=True)`; `lstrip()`/`rstrip()` per flags. |
| `StripAccents` | `_StripAccents` | **STUB** — pass-through (accent stripping not implemented). |
| `Replace` | `_Replace` | Ctor `Replace(pattern, content)`; `str.replace(pattern, content)`. |
| `Sequence` | `_Sequence` | Ctor `Sequence(normalizers)`; applies each sub-normalizer in order. |
| `BertNormalizer` | `_BertNormalizer` | Ctor `BertNormalizer(clean_text=True, handle_chinese_chars=True, strip_accents=None, lowercase=True)`. **Partial:** only lowercasing is implemented; other flags stored-and-ignored (actually dropped — only `lowercase` is kept). |

### `pre_tokenizers` (namespace class)

HF-style namespace of pre-tokenizer classes. Each instance is callable;
`pre_tokenize_str(text)` returns a list of `(chunk, (start, end))` tuples.

| Attribute | Class | Behavior |
| --- | --- | --- |
| `WhitespaceSplit` | `_WhitespaceSplit` | Splits on runs of whitespace via `str.split()`, tracking offsets. |
| `Whitespace` | `_WhitespaceSplit` | Alias of `WhitespaceSplit` (no character-class whitespace here). |
| `BertPreTokenizer` | `_Punctuation` | Mapped to the punctuation splitter (approximation of BERT's pre-tokenizer). |
| `ByteLevel` | `_ByteLevel` | **Partial** — behaves as whitespace split; no byte-level alphabet mapping. |
| `Punctuation` | `_Punctuation` | Splits ASCII punctuation (set `!"#$%&'()*+,-./:;<=>?@[\\]^_\`{|}~`) into single-char tokens. |
| `Sequence` | `_Sequence_PT` | Ctor `Sequence(pretokenizers)`; applies each pre-tokenizer in order over the chunk stream. |

### `processors` (namespace class)

HF-style namespace of post-processor classes. **All are partial:** `process()`
returns the encoding unchanged (no special tokens are ever inserted), so
`add_special_tokens` in `Tokenizer.encode` has no effect. Only
`num_special_tokens_to_add()` computes real counts, used for bookkeeping.

| Attribute | Class | Behavior |
| --- | --- | --- |
| `BertProcessing` | `_BertProcessing` | Ctor `BertProcessing(sep, cls)`; `num_special_tokens_to_add` → 3 if pair else 2. `sep`/`cls` may be strings or `AddedToken`s; only stored. |
| `RobertaProcessing` | `_RobertaProcessing` | Ctor `RobertaProcessing(sep, cls, trim_offsets=True, add_prefix_space=True)`; counts 4 if pair else 2; other flags accepted and ignored. |
| `TemplateProcessing` | `_TemplateProcessing` | **STUB** — ctor `TemplateProcessing(single="", pair="", special_tokens=None)` does nothing (`pass`); `process()` is the identity. |
| `ByteLevel` | `_PostProcessor` | Identity processor; `num_special_tokens_to_add` → 0. |

### `decoders` (namespace class)

HF-style namespace of decoder classes; each instance is callable,
`decode(tokens)` → str.

| Attribute | Class | Behavior |
| --- | --- | --- |
| `ByteLevel` | `_ByteLevelDecoder` | Joins tokens with no separator (`''.join`). |
| `WordPiece` | `_WordPieceDecoder` | Ctor `WordPiece(prefix='##', cleanup=True)`; re-attaches `##` continuation pieces without space, inserts a space before each new word. |
| `BPEDecoder` | `_Decoder` | Base decoder: joins tokens with a single space. |
| `Strip` | `_StripDecoder` | `t.strip()` on each token, then space-join. |

### `BpeTrainer(vocab_size=30000, min_frequency=2, special_tokens=None, **kwargs)`

Parameter holder for BPE training. **STUB** — stores `vocab_size`,
`min_frequency`, `special_tokens`; has no `train` method. Consumed by
`Tokenizer.train_from_iterator`.

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `vocab_size` | int | `30000` | Target vocab size. |
| `min_frequency` | int | `2` | Minimum corpus frequency for a token to enter the vocab. |
| `special_tokens` | list | `None` | Tokens inserted at the front of the vocab. |
| `**kwargs` | — | — | Swallowed for HF API compatibility. |

### `WordPieceTrainer(vocab_size=30000, min_frequency=2, special_tokens=None, **kwargs)`

**STUB** — same parameter surface and role as `BpeTrainer` (used by
`train_from_iterator` for filtering thresholds).

### `WordLevelTrainer(vocab_size=30000, min_frequency=2, special_tokens=None, **kwargs)`

**STUB** — same parameter surface and role as `BpeTrainer`.

### `UnigramTrainer(vocab_size=8000, special_tokens=None, **kwargs)`

**STUB** — like the other trainers but with no `min_frequency` parameter
(default `vocab_size` 8000, matching HF's unigram default).

### `trainers` (namespace class)

Namespace mapping HF names to the trainer classes: `BpeTrainer` →
`BpeTrainer`, `WordPieceTrainer` → `WordPieceTrainer`, `WordLevelTrainer` →
`WordLevelTrainer`, `UnigramTrainer` → `UnigramTrainer`.

### `Tokenizer(model=None)`

Main entry point, mirroring HF `Tokenizer`.

| Name | Type | Default | Description |
| --- | --- | --- | --- |
| `model` | model instance | `None` | One of `BPE`, `WordPiece`, `WordLevel`, `Unigram`; defaults to an internal whitespace `_BaseModel`. |

Public instance attributes: `vocab_size` (int, from the model at construction),
`normalizer`, `pre_tokenizer`, `post_processor`, `decoder` (all `None` until
assigned), `padding`, `truncation` (`None` until enabled), and the special
token strings `unk_token='[UNK]'`, `sep_token='[SEP]'`, `pad_token='[PAD]'`,
`cls_token='[CLS]'`, `mask_token='[MASK]'`.

#### `get_vocab(with_added_tokens=True)`
- **Signature:** `get_vocab(with_added_tokens=True)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `with_added_tokens` | bool | `True` | Include tokens registered via `add_tokens`; added ids are appended after the model vocab. |
- **Returns:** `dict` — token→id copy.
- **Errors:** none.

#### `get_vocab_size(with_added_tokens=True)`
- **Signature:** `get_vocab_size(with_added_tokens=True)`
- **Parameters:** as `get_vocab`.
- **Returns:** `int`.
- **Errors:** none.

#### `token_to_id(token)`
- **Signature:** `token_to_id(token)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `token` | str | — | Token string. |
- **Returns:** `int` id, or `None` if the token is unknown (the `AddedToken` fallback path returns an id only if the token was added via `add_tokens`).
- **Errors:** none.

#### `id_to_token(id)`
- **Signature:** `id_to_token(id)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `id` | int | — | Token id. |
- **Returns:** token string, or `None` if unknown.
- **Errors:** none.

#### `add_tokens(tokens)`
- **Signature:** `add_tokens(tokens)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `tokens` | list | — | Strings or `AddedToken`s to add. |
- **Returns:** `int` — number actually added (tokens already in the model vocab are skipped).
- **Errors:** none. Added tokens receive sequential ids after the current vocab and are recorded in `_added_tokens` with an `_id` attribute.

#### `add_special_tokens(special_tokens)`
- **Signature:** `add_special_tokens(special_tokens)`
- **Parameters:** same as `add_tokens`.
- **Returns:** `int` count added.
- **Errors:** none. Thin alias of `add_tokens` (no special handling).

#### `encode(sequence, pair=None, add_special_tokens=True, is_pretokenized=False)`
- **Signature:** `encode(sequence, pair=None, add_special_tokens=True, is_pretokenized=False)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `sequence` | str | — | Text to encode. | | `pair` | str | `None` | HF second sequence; accepted but ignored (single sequence only). | | `add_special_tokens` | bool | `True` | No-op — post-processors never insert special tokens (see `processors`). | | `is_pretokenized` | bool | `False` | Accepted; the input is treated as raw text regardless. |
- **Returns:** `Encoding` with ids, tokens, and char offsets.
- **Errors:** none. Unknown tokens are **dynamically registered** into the model vocab so `decode` can round-trip; offsets are located by forward `str.find` from the previous token's end (fallback to running position).

#### `encode_batch(sequences, add_special_tokens=True, is_pretokenized=False)`
- **Signature:** `encode_batch(sequences, add_special_tokens=True, is_pretokenized=False)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `sequences` | list | — | Iterable of strings. | | others | — | — | As `encode`; passed through. |
- **Returns:** list of `Encoding`.
- **Errors:** none.

#### `batch_encode_plus(sequences, add_special_tokens=True, **kwargs)`
- **Signature:** `batch_encode_plus(sequences, add_special_tokens=True, **kwargs)`
- **Parameters:** as `encode_batch`; extra kwargs swallowed.
- **Returns:** list of `Encoding`.
- **Errors:** none. Transformers-style alias of `encode_batch`.

#### `decode(ids, skip_special_tokens=True)`
- **Signature:** `decode(ids, skip_special_tokens=True)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `ids` | list | — | Token ids. | | `skip_special_tokens` | bool | `True` | Drop tokens equal to `unk_token`, `sep_token`, `pad_token`, `cls_token`, or `mask_token`. |
- **Returns:** `str` — decoded via `self.decoder` if set, else space-joined tokens. Unknown ids are skipped silently.
- **Errors:** none.

#### `decode_batch(batch, skip_special_tokens=True)`
- **Signature:** `decode_batch(batch, skip_special_tokens=True)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `batch` | list | — | Iterable of id lists. | | `skip_special_tokens` | bool | `True` | As `decode`. |
- **Returns:** list of strings.
- **Errors:** none.

#### `enable_padding(direction='right', pad_id=0, pad_type_id=0, pad_token='[PAD]', length=None, pad_to_multiple_of=None)`
- **Signature:** `enable_padding(direction='right', pad_id=0, pad_type_id=0, pad_token='[PAD]', length=None, pad_to_multiple_of=None)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `direction` | str | `'right'` | Recorded only (see note). | | `pad_id` | int | `0` | Recorded only. | | `pad_type_id` | int | `0` | Accepted but not stored. | | `pad_token` | str | `'[PAD]'` | Recorded only. | | `length` | int/None | `None` | Recorded only. | | `pad_to_multiple_of` | int/None | `None` | Accepted but ignored. |
- **Returns:** `None`.
- **Errors:** none. Note: stores a `padding` dict but `encode` never applies it — call `Encoding.pad()` manually.

#### `no_padding()`
- **Signature:** `no_padding()`
- **Returns:** `None` — clears `self.padding`.
- **Errors:** none.

#### `enable_truncation(max_length, stride=0, strategy='longest_first', direction='right')`
- **Signature:** `enable_truncation(max_length, stride=0, strategy='longest_first', direction='right')`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `max_length` | int | — | Recorded only (see note). | | `stride` | int | `0` | Recorded. | | `strategy` | str | `'longest_first'` | Accepted but ignored. | | `direction` | str | `'right'` | Recorded. |
- **Returns:** `None`.
- **Errors:** none. Note: as with padding, `encode` does not apply truncation — call `Encoding.truncate()` manually.

#### `no_truncation()`
- **Signature:** `no_truncation()`
- **Returns:** `None` — clears `self.truncation`.
- **Errors:** none.

#### `save(path, pretty=True)`
- **Signature:** `save(path, pretty=True)`
- **Returns:** —
- **Errors:** always raises `NotImplementedError("File I/O unavailable on bare-metal NexusAI OS")`. **STUB** — no filesystem from this shim.

#### `to_str(pretty=False)`
- **Signature:** `to_str(pretty=False)`
- **Returns:** the literal string `'{}'` regardless of the tokenizer's state. **STUB** — placeholder, not a serialization.

#### `from_str(json_str)` (static)
- **Signature:** `from_str(json_str)`
- **Returns:** a new empty `Tokenizer()` (default model, no vocab). **STUB** — the JSON input is ignored.

#### `from_file(path)` (static)
- **Signature:** `from_file(path)`
- **Returns:** —
- **Errors:** always raises `NotImplementedError("File I/O unavailable on bare-metal NexusAI OS")`. **STUB**.

#### `from_pretrained(identifier, revision=None, auth_token=None)` (static)
- **Signature:** `from_pretrained(identifier, revision=None, auth_token=None)`
- **Returns:** —
- **Errors:** always raises `NotImplementedError` with guidance to build the tokenizer manually: `Tokenizer(WordPiece(vocab))` plus `add_tokens()`. **STUB** — no network/file access.

#### `train(files, trainer=None)`
- **Signature:** `train(files, trainer=None)`
- **Returns:** —
- **Errors:** always raises `NotImplementedError("File I/O unavailable on bare-metal NexusAI OS")`. **STUB** — use `train_from_iterator` for in-memory corpora.

#### `train_from_iterator(iterator, trainer=None, length=None, **kwargs)`
- **Signature:** `train_from_iterator(iterator, trainer=None, length=None, **kwargs)`
- **Parameters:** | Name | Type | Default | Description | | --- | --- | --- | --- | | `iterator` | iterable | — | Iterable of text lines; whitespace-split tokens are frequency-counted. | | `trainer` | trainer instance | `None` | Supplies `min_frequency`, `vocab_size`, `special_tokens`; defaults freq ≥ 2, size ≤ 30000. | | `length` | int/None | `None` | Accepted but ignored. | | `**kwargs` | — | — | `vocab_size` override takes precedence over the trainer's. |
- **Returns:** `None` — mutates the model vocab in place: trainer `special_tokens` first, then frequency-filtered, frequency-sorted tokens, ids appended sequentially.
- **Errors:** none. Only in-memory training path available; counts `>= min_frequency` are kept, sorted by descending count, truncated to `vocab_size`.

## Example

Building a WordPiece tokenizer manually (the pattern `from_pretrained`
recommends), based on the error-message guidance in the source:

```python
import tokenizers

vocab = {'[UNK]': 0, '[PAD]': 1, 'hello': 2, 'world': 3, '##s': 4}
tk = tokenizers.Tokenizer(tokenizers.WordPiece(vocab))
tk.add_special_tokens(['[CLS]', '[SEP]'])

enc = tk.encode('hello world')
print(enc.ids, enc.tokens)        # [2, 3] ['hello', 'world']
print(enc.token_to_chars(1))      # (6, 11)

# Unknown tokens are registered on the fly so decode round-trips:
enc2 = tk.encode('hello worlds')
print(tk.decode(enc2.ids))        # 'hello worlds'

# Manual padding (enable_padding records but does not apply):
enc.pad(4, pad_id=1, pad_token='[PAD]')
print(enc.attention_mask)         # [1, 1, 0, 0]

# In-memory vocab training (train_from_iterator is the only working path):
tr = tokenizers.trainers.WordLevelTrainer(vocab_size=100, min_frequency=1)
tk.train_from_iterator(['alpha beta alpha', 'beta gamma'], trainer=tr)
```
