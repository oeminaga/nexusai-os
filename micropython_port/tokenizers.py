# tokenizers -- lightweight NexusAI OS stub for MicroPython bare-metal
# Provides: Tokenizer, Encoding, BPE, WordPiece, WordLevel, Unigram,
#           pre_tokenizers, normalizers, processors, decoders, trainers
# Constraints: no @property, no set(), no collections, no networking

_bstr        = str
_blist       = list
_blen        = len
_brange      = range
_bdict       = dict
_bisinstance = isinstance
_bint        = int
_bsorted     = sorted

# ─── AddedToken ──────────────────────────────────────────────────────────────

class AddedToken:
    def __init__(self, content, single_word=False, lstrip=False,
                 rstrip=False, normalized=True, special=False):
        self.content     = _bstr(content)
        self.single_word = single_word
        self.lstrip      = lstrip
        self.rstrip      = rstrip
        self.normalized  = normalized
        self.special     = special
    def __repr__(self):
        return 'AddedToken("{}")'.format(self.content)
    def __str__(self): return self.content

# ─── Encoding (result of encode / batch_encode) ───────────────────────────────

class Encoding:
    def __init__(self, ids=None, tokens=None, type_ids=None,
                 attention_mask=None, offsets=None):
        self.ids             = _blist(ids or [])
        self.tokens          = _blist(tokens or [])
        self.type_ids        = _blist(type_ids or [0] * _blen(self.ids))
        self.attention_mask  = _blist(attention_mask or [1] * _blen(self.ids))
        self.offsets         = _blist(offsets or [(0, 0)] * _blen(self.ids))
        self.special_tokens_mask = [0] * _blen(self.ids)

    def __len__(self):        return _blen(self.ids)
    def __repr__(self):
        return 'Encoding(ids={}, tokens={})'.format(self.ids, self.tokens)

    def char_to_token(self, char_pos, sequence_index=0):
        for i, (start, end) in enumerate(self.offsets):
            if start <= char_pos < end: return i
        return None

    def token_to_chars(self, token_index):
        if 0 <= token_index < _blen(self.offsets):
            return self.offsets[token_index]
        return None

    def pad(self, length, pad_id=0, pad_token='[PAD]', direction='right'):
        n = _blen(self.ids)
        if n >= length: return
        diff = length - n
        if direction == 'right':
            self.ids            += [pad_id]   * diff
            self.tokens         += [pad_token]* diff
            self.type_ids       += [0]        * diff
            self.attention_mask += [0]        * diff
            self.offsets        += [(0, 0)]   * diff
        else:
            self.ids            = [pad_id]    * diff + self.ids
            self.tokens         = [pad_token] * diff + self.tokens
            self.type_ids       = [0]         * diff + self.type_ids
            self.attention_mask = [0]         * diff + self.attention_mask
            self.offsets        = [(0, 0)]    * diff + self.offsets

    def truncate(self, max_length, stride=0, direction='right'):
        if _blen(self.ids) <= max_length: return
        if direction == 'right':
            self.ids             = self.ids[:max_length]
            self.tokens          = self.tokens[:max_length]
            self.type_ids        = self.type_ids[:max_length]
            self.attention_mask  = self.attention_mask[:max_length]
            self.offsets         = self.offsets[:max_length]
        else:
            self.ids             = self.ids[-max_length:]
            self.tokens          = self.tokens[-max_length:]
            self.type_ids        = self.type_ids[-max_length:]
            self.attention_mask  = self.attention_mask[-max_length:]
            self.offsets         = self.offsets[-max_length:]


# ─── Base model (fallback whitespace tokenizer) ───────────────────────────────

class _BaseModel:
    def __init__(self):
        self.vocab  = {}   # token → id
        self._rev   = {}   # id → token

    def _tokenize(self, text):
        """Whitespace-split tokenisation used as fallback."""
        tokens = []
        buf    = []
        for ch in text:
            if ch in ' \t\n\r':
                if buf: tokens.append(''.join(buf)); buf = []
            else:
                buf.append(ch)
        if buf: tokens.append(''.join(buf))
        return tokens

    def token_to_id(self, token):   return self.vocab.get(token)
    def id_to_token(self, id):      return self._rev.get(id)
    def get_vocab(self):            return _bdict(self.vocab)
    def get_vocab_size(self):       return _blen(self.vocab)


class BPE(_BaseModel):
    def __init__(self, vocab=None, merges=None, **kwargs):
        super().__init__()
        if vocab: self.vocab = _bdict(vocab)
        self._merges = _blist(merges or [])
        self._rev = {v: k for k, v in self.vocab.items()}


class WordPiece(_BaseModel):
    def __init__(self, vocab=None, unk_token='[UNK]',
                 continuing_subword_prefix='##', **kwargs):
        super().__init__()
        self.unk_token = unk_token
        self.prefix    = continuing_subword_prefix
        if vocab: self.vocab = _bdict(vocab)
        self._rev = {v: k for k, v in self.vocab.items()}

    def _tokenize(self, text):
        tokens = []
        for word in text.split():
            subtokens = self._wp_tokenize(word)
            tokens.extend(subtokens)
        return tokens

    def _wp_tokenize(self, word):
        if word in self.vocab: return [word]
        # greedy left-to-right
        out = []
        start = 0
        n = _blen(word)
        while start < n:
            end = n
            found = None
            while start < end:
                sub = ('' if start == 0 else self.prefix) + word[start:end]
                if sub in self.vocab:
                    found = sub; break
                end -= 1
            if found is None:
                return [self.unk_token]
            out.append(found)
            start = end
        return out


class WordLevel(_BaseModel):
    def __init__(self, vocab=None, unk_token='[UNK]', **kwargs):
        super().__init__()
        self.unk_token = unk_token
        if vocab: self.vocab = _bdict(vocab)
        self._rev = {v: k for k, v in self.vocab.items()}


class Unigram(_BaseModel):
    def __init__(self, vocab=None, unk_id=0, **kwargs):
        super().__init__()
        self.unk_id = unk_id
        if vocab:
            for token, score in vocab:
                idx = _blen(self.vocab)
                self.vocab[token] = idx
                self._rev[idx] = token


# ─── Normalizers ─────────────────────────────────────────────────────────────

class _Normalizer:
    def normalize_str(self, text): return text
    def __call__(self, text):      return self.normalize_str(text)

class _NFC(_Normalizer):
    pass  # Unicode NFC unavailable; pass-through

class _NFD(_Normalizer):
    pass

class _NFKC(_Normalizer):
    pass

class _NFKD(_Normalizer):
    pass

class _Lowercase(_Normalizer):
    def normalize_str(self, text): return text.lower()

class _Uppercase(_Normalizer):
    def normalize_str(self, text): return text.upper()

class _Strip(_Normalizer):
    def __init__(self, left=True, right=True):
        self.left = left; self.right = right
    def normalize_str(self, t):
        if self.left:  t = t.lstrip()
        if self.right: t = t.rstrip()
        return t

class _StripAccents(_Normalizer): pass

class _Replace(_Normalizer):
    def __init__(self, pattern, content):
        self._pat = _bstr(pattern); self._rep = _bstr(content)
    def normalize_str(self, t):
        return t.replace(self._pat, self._rep)

class _Sequence(_Normalizer):
    def __init__(self, normalizers):
        self._norms = _blist(normalizers)
    def normalize_str(self, t):
        for n in self._norms: t = n.normalize_str(t)
        return t

class _BertNormalizer(_Normalizer):
    def __init__(self, clean_text=True, handle_chinese_chars=True,
                 strip_accents=None, lowercase=True):
        self.lowercase = lowercase
    def normalize_str(self, t):
        if self.lowercase: t = t.lower()
        return t

class normalizers:
    NFC            = _NFC
    NFD            = _NFD
    NFKC           = _NFKC
    NFKD           = _NFKD
    Lowercase      = _Lowercase
    Uppercase      = _Uppercase
    Strip          = _Strip
    StripAccents   = _StripAccents
    Replace        = _Replace
    Sequence       = _Sequence
    BertNormalizer = _BertNormalizer


# ─── Pre-tokenizers ───────────────────────────────────────────────────────────

class _PreTokenizer:
    def pre_tokenize_str(self, text): return [(text, (0, _blen(text)))]
    def __call__(self, text): return self.pre_tokenize_str(text)

class _WhitespaceSplit(_PreTokenizer):
    def pre_tokenize_str(self, text):
        out = []; pos = 0
        for tok in text.split():
            idx = text.find(tok, pos)
            out.append((tok, (idx, idx + _blen(tok))))
            pos = idx + _blen(tok)
        return out

class _ByteLevel(_PreTokenizer):
    def pre_tokenize_str(self, text):
        out = []; pos = 0
        for tok in text.split():
            idx = text.find(tok, pos)
            out.append((tok, (idx, idx + _blen(tok))))
            pos = idx + _blen(tok)
        return out

class _Punctuation(_PreTokenizer):
    _PUNCT = '!"#$%&\'()*+,-./:;<=>?@[\\]^_`{|}~'
    def pre_tokenize_str(self, text):
        out = []; buf = []; start = 0; pos = 0
        for ch in text:
            if ch in self._PUNCT:
                if buf: out.append((''.join(buf), (start, pos)))
                out.append((ch, (pos, pos + 1)))
                buf = []; start = pos + 1
            else:
                if not buf: start = pos
                buf.append(ch)
            pos += 1
        if buf: out.append((''.join(buf), (start, pos)))
        return out

class _Sequence_PT(_PreTokenizer):
    def __init__(self, pretokenizers):
        self._pts = _blist(pretokenizers)
    def pre_tokenize_str(self, text):
        result = [text]
        for pt in self._pts:
            new = []
            for chunk, _ in (result if isinstance(result[0], tuple) else [(t, (0,0)) for t in result]):
                new.extend(pt.pre_tokenize_str(chunk))
            result = new
        return result

class pre_tokenizers:
    WhitespaceSplit    = _WhitespaceSplit
    Whitespace         = _WhitespaceSplit
    BertPreTokenizer   = _Punctuation
    ByteLevel          = _ByteLevel
    Punctuation        = _Punctuation
    Sequence           = _Sequence_PT


# ─── Post-processors ──────────────────────────────────────────────────────────

class _PostProcessor:
    def process(self, encoding, pair=None, add_special_tokens=True):
        return encoding
    def num_special_tokens_to_add(self, is_pair=False): return 0

class _BertProcessing(_PostProcessor):
    def __init__(self, sep, cls):
        self._sep = sep; self._cls = cls
    def num_special_tokens_to_add(self, is_pair=False): return 3 if is_pair else 2

class _RobertaProcessing(_PostProcessor):
    def __init__(self, sep, cls, trim_offsets=True, add_prefix_space=True):
        self._sep = sep; self._cls = cls
    def num_special_tokens_to_add(self, is_pair=False): return 4 if is_pair else 2

class _TemplateProcessing(_PostProcessor):
    def __init__(self, single="", pair="", special_tokens=None):
        pass

class processors:
    BertProcessing     = _BertProcessing
    RobertaProcessing  = _RobertaProcessing
    TemplateProcessing = _TemplateProcessing
    ByteLevel          = _PostProcessor


# ─── Decoders ────────────────────────────────────────────────────────────────

class _Decoder:
    def decode(self, tokens): return ' '.join(tokens)
    def __call__(self, tokens): return self.decode(tokens)

class _ByteLevelDecoder(_Decoder):
    def decode(self, tokens): return ''.join(tokens)

class _WordPieceDecoder(_Decoder):
    def __init__(self, prefix='##', cleanup=True):
        self._prefix = prefix
    def decode(self, tokens):
        out = []
        for tok in tokens:
            if tok.startswith(self._prefix): out.append(tok[_blen(self._prefix):])
            else: out.append(' ' + tok if out else tok)
        return ''.join(out).strip()

class _StripDecoder(_Decoder):
    def decode(self, tokens): return ' '.join(t.strip() for t in tokens)

class decoders:
    ByteLevel  = _ByteLevelDecoder
    WordPiece  = _WordPieceDecoder
    BPEDecoder = _Decoder
    Strip      = _StripDecoder


# ─── Trainers ─────────────────────────────────────────────────────────────────

class BpeTrainer:
    def __init__(self, vocab_size=30000, min_frequency=2,
                 special_tokens=None, **kwargs):
        self.vocab_size     = vocab_size
        self.min_frequency  = min_frequency
        self.special_tokens = _blist(special_tokens or [])

class WordPieceTrainer:
    def __init__(self, vocab_size=30000, min_frequency=2,
                 special_tokens=None, **kwargs):
        self.vocab_size     = vocab_size
        self.min_frequency  = min_frequency
        self.special_tokens = _blist(special_tokens or [])

class WordLevelTrainer:
    def __init__(self, vocab_size=30000, min_frequency=2,
                 special_tokens=None, **kwargs):
        self.vocab_size     = vocab_size
        self.min_frequency  = min_frequency
        self.special_tokens = _blist(special_tokens or [])

class UnigramTrainer:
    def __init__(self, vocab_size=8000, special_tokens=None, **kwargs):
        self.vocab_size     = vocab_size
        self.special_tokens = _blist(special_tokens or [])

class trainers:
    BpeTrainer       = BpeTrainer
    WordPieceTrainer = WordPieceTrainer
    WordLevelTrainer = WordLevelTrainer
    UnigramTrainer   = UnigramTrainer


# ─── Tokenizer ────────────────────────────────────────────────────────────────

class Tokenizer:
    def __init__(self, model=None):
        self._model       = model or _BaseModel()
        self.vocab_size   = self._model.get_vocab_size()
        self.normalizer   = None
        self.pre_tokenizer= None
        self.post_processor = None
        self.decoder      = None
        self._added_tokens= {}   # token → AddedToken
        self.padding      = None
        self.truncation   = None
        # Common special tokens (populated by model-specific from_pretrained)
        self.unk_token     = '[UNK]'
        self.sep_token     = '[SEP]'
        self.pad_token     = '[PAD]'
        self.cls_token     = '[CLS]'
        self.mask_token    = '[MASK]'

    # ── vocab ──────────────────────────────────────────────────────────────
    def get_vocab(self, with_added_tokens=True):
        v = _bdict(self._model.vocab)
        if with_added_tokens:
            for tok, at in self._added_tokens.items():
                if tok not in v:
                    v[tok] = _blen(v)
        return v

    def get_vocab_size(self, with_added_tokens=True):
        return _blen(self.get_vocab(with_added_tokens))

    def token_to_id(self, token):
        tid = self._model.token_to_id(token)
        if tid is not None: return tid
        at  = self._added_tokens.get(token)
        return at._id if (at and hasattr(at, '_id')) else None

    def id_to_token(self, id):
        return self._model.id_to_token(id)

    def add_tokens(self, tokens):
        added = 0
        for tok in tokens:
            s = _bstr(tok) if not _bisinstance(tok, AddedToken) else tok.content
            if s not in self._model.vocab:
                idx = self.get_vocab_size(True)
                self._model.vocab[s] = idx
                self._model._rev[idx] = s
                at = tok if _bisinstance(tok, AddedToken) else AddedToken(s)
                at._id = idx
                self._added_tokens[s] = at
                added += 1
        return added

    def add_special_tokens(self, special_tokens):
        return self.add_tokens(special_tokens)

    # ── encoding ───────────────────────────────────────────────────────────
    def _normalize(self, text):
        if self.normalizer: return self.normalizer.normalize_str(text)
        return text

    def _pre_tokenize(self, text):
        if self.pre_tokenizer:
            return self.pre_tokenizer.pre_tokenize_str(text)
        return [(text, (0, _blen(text)))]

    def _model_tokenize(self, text):
        return self._model._tokenize(text)

    def encode(self, sequence, pair=None, add_special_tokens=True,
               is_pretokenized=False):
        seq = self._normalize(_bstr(sequence))
        raw_tokens = self._model_tokenize(seq)
        vocab  = self._model.vocab
        ids    = []
        tokens = []
        offsets= []
        pos    = 0
        for tok in raw_tokens:
            tid = vocab.get(tok)
            if tid is None:
                for added, at in self._added_tokens.items():
                    if added == tok:
                        tid = getattr(at, '_id', None)
                        break
            if tid is None:
                # Dynamically register unknown token so decode can round-trip
                tid = _blen(vocab)
                self._model.vocab[tok] = tid
                self._model._rev[tid] = tok
            ids.append(tid)
            tokens.append(tok)
            idx = seq.find(tok, pos)
            if idx == -1: idx = pos
            offsets.append((idx, idx + _blen(tok)))
            pos = idx + _blen(tok)
        return Encoding(ids, tokens, offsets=offsets)

    def encode_batch(self, sequences, add_special_tokens=True,
                     is_pretokenized=False):
        return [self.encode(s, add_special_tokens=add_special_tokens)
                for s in sequences]

    def batch_encode_plus(self, sequences, add_special_tokens=True, **kwargs):
        return self.encode_batch(sequences, add_special_tokens=add_special_tokens)

    def decode(self, ids, skip_special_tokens=True):
        tokens = []
        for i in ids:
            tok = self.id_to_token(i)
            if tok is None: continue
            if skip_special_tokens:
                specials = [self.unk_token, self.sep_token,
                            self.pad_token, self.cls_token, self.mask_token]
                if tok in specials: continue
            tokens.append(tok)
        if self.decoder: return self.decoder.decode(tokens)
        return ' '.join(tokens)

    def decode_batch(self, batch, skip_special_tokens=True):
        return [self.decode(ids, skip_special_tokens) for ids in batch]

    # ── padding / truncation ───────────────────────────────────────────────
    def enable_padding(self, direction='right', pad_id=0, pad_type_id=0,
                       pad_token='[PAD]', length=None, pad_to_multiple_of=None):
        self.padding = {'direction': direction, 'pad_id': pad_id,
                        'pad_token': pad_token, 'length': length}

    def no_padding(self):    self.padding = None

    def enable_truncation(self, max_length, stride=0, strategy='longest_first',
                          direction='right'):
        self.truncation = {'max_length': max_length, 'stride': stride,
                           'direction': direction}

    def no_truncation(self): self.truncation = None

    # ── persistence stubs ──────────────────────────────────────────────────
    def save(self, path, pretty=True):
        raise NotImplementedError("File I/O unavailable on bare-metal NexusAI OS")

    def to_str(self, pretty=False):
        return '{}'  # minimal JSON stub

    @staticmethod
    def from_str(json_str):
        return Tokenizer()

    @staticmethod
    def from_file(path):
        raise NotImplementedError("File I/O unavailable on bare-metal NexusAI OS")

    @staticmethod
    def from_pretrained(identifier, revision=None, auth_token=None):
        raise NotImplementedError(
            "Network/file I/O unavailable on bare-metal NexusAI OS. "
            "Build a Tokenizer manually with Tokenizer(WordPiece(vocab)) "
            "and call add_tokens().")

    def train(self, files, trainer=None):
        raise NotImplementedError("File I/O unavailable on bare-metal NexusAI OS")

    def train_from_iterator(self, iterator, trainer=None, length=None, **kwargs):
        """Train on an in-memory iterator (basic frequency counting)."""
        vocab = {}
        for line in iterator:
            for tok in _bstr(line).split():
                vocab[tok] = vocab.get(tok, 0) + 1
        min_freq = trainer.min_frequency if trainer else 2
        max_vocab = kwargs.get('vocab_size',
                    trainer.vocab_size if trainer else 30000)
        filtered = _bsorted(
            [(t, c) for t, c in vocab.items() if c >= min_freq],
            key=lambda x: -x[1])[:max_vocab]
        specials = trainer.special_tokens if trainer else []
        for sp in specials:
            s = _bstr(sp) if not _bisinstance(sp, AddedToken) else sp.content
            if s not in self._model.vocab:
                idx = _blen(self._model.vocab)
                self._model.vocab[s] = idx
                self._model._rev[idx] = s
        for tok, _ in filtered:
            if tok not in self._model.vocab:
                idx = _blen(self._model.vocab)
                self._model.vocab[tok] = idx
                self._model._rev[idx] = tok

    def __repr__(self):
        return 'Tokenizer(vocab_size={})'.format(self.get_vocab_size())
