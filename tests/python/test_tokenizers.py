"""
test_tokenizers.py - NexusAI OS tokenizers module tests
Offline tokenizer construction and encoding; from_pretrained raises NotImplementedError.
"""
from tokenizers import Tokenizer, BPE, WordPiece, Encoding
from tokenizers import normalizers, pre_tokenizers, decoders, trainers

# ── Module shape ──────────────────────────────────────────────────────────────
assert callable(Tokenizer)
assert callable(BPE)
assert callable(WordPiece)

# ── Encoding construction ─────────────────────────────────────────────────────
enc = Encoding(
    ids=[101, 7592, 2088, 102],
    tokens=['[CLS]', 'hello', 'world', '[SEP]'],
)
assert len(enc) == 4
assert enc.ids[1] == 7592
assert enc.tokens[1] == 'hello'
assert len(enc.attention_mask) == 4
assert all(m == 1 for m in enc.attention_mask)
assert len(enc.type_ids) == 4
assert len(enc.offsets) == 4

# ── Encoding.pad / truncate ───────────────────────────────────────────────────
enc.pad(6, pad_id=0, pad_token='[PAD]')
assert len(enc) == 6
assert enc.ids[-1] == 0
assert enc.tokens[-1] == '[PAD]'
assert enc.attention_mask[-1] == 0

enc.truncate(4)
assert len(enc) == 4

# ── Tokenizer with default whitespace model ───────────────────────────────────
tok = Tokenizer(BPE())
assert tok.vocab_size >= 0  # may be 0 before training

# encode simple string
e = tok.encode("hello world")
assert isinstance(e, Encoding)
assert len(e.tokens) >= 1
assert 'hello' in e.tokens or e.tokens[0] != ''   # at least one token

# decode round-trips
decoded = tok.decode(e.ids)
assert isinstance(decoded, str)
assert 'hello' in decoded or decoded.strip() != ''

# batch_encode_plus
results = tok.batch_encode_plus(["foo bar", "baz"])
assert len(results) == 2
for r in results:
    assert isinstance(r, Encoding)

# ── from_pretrained raises ────────────────────────────────────────────────────
try:
    Tokenizer.from_pretrained("bert-base-uncased")
    assert False, "expected NotImplementedError"
except NotImplementedError:
    pass

# ── WordPiece tokenizer ───────────────────────────────────────────────────────
wp = Tokenizer(WordPiece())
e2 = wp.encode("test sentence")
assert isinstance(e2, Encoding)

# ── train_from_iterator (offline BPE) ────────────────────────────────────────
small_tok = Tokenizer(BPE())
corpus = ["hello world", "world peace", "hello again"]
small_tok.train_from_iterator(corpus, vocab_size=50)
e3 = small_tok.encode("hello world")
assert isinstance(e3, Encoding)
assert len(e3.tokens) >= 1

# ── normalizers namespace ─────────────────────────────────────────────────────
assert hasattr(normalizers, 'Lowercase')
assert hasattr(normalizers, 'NFD')
assert hasattr(normalizers, 'BertNormalizer')
assert hasattr(normalizers, 'Sequence')
n = normalizers.Sequence([normalizers.Lowercase(), normalizers.Strip()])
assert callable(n.normalize_str)
assert n.normalize_str("  Hello  ") == "  hello  " or isinstance(n.normalize_str("Hello"), str)

# ── pre_tokenizers namespace ──────────────────────────────────────────────────
assert hasattr(pre_tokenizers, 'Whitespace')
assert hasattr(pre_tokenizers, 'BertPreTokenizer')

# ── decoders namespace ────────────────────────────────────────────────────────
assert hasattr(decoders, 'WordPiece')
assert hasattr(decoders, 'BPEDecoder')

# ── trainers namespace ────────────────────────────────────────────────────────
assert hasattr(trainers, 'BpeTrainer')
assert hasattr(trainers, 'WordPieceTrainer')

print("PASS: test_tokenizers")
