# Built-in standard modules

These come from MicroPython itself and need no file. They hold less than the
CPython modules of the same name; what is listed as absent raises
`AttributeError` or `ImportError`. `micropython_port/mpconfigport.h` decides
what is built in, and `make test-python-stdlib` checks it in QEMU.

| Module | What is there | Not there / differences |
|---|---|---|
| `array` | `array` | no `tobytes` / `frombytes`: use `bytes(a)`, `array(tc, raw)` |
| `binascii` | `hexlify`, `unhexlify`, `a2b_base64`, `b2a_base64`, `crc32` | |
| `collections` | `namedtuple`, `OrderedDict`, `deque`, `defaultdict`, `Counter` | `deque` needs both arguments, `deque((), 10)`, and has `append` and `popleft` only. `defaultdict` and `Counter` print as a plain dict; copy one into a dict with `dict(c.items())`, not `dict(c)` |
| `gc` | `collect`, `enable`, `disable`, `isenabled`, `mem_free`, `mem_alloc` | |
| `io` | `StringIO`, `BytesIO`, `open` | |
| `json` | `dumps`, `loads`, `dump`, `load` | no `indent` |
| `math` | constants, roots (`sqrt`, `cbrt`, `isqrt`), powers, logarithms (also `log1p`), trigonometric and hyperbolic functions, `floor`, `ceil`, `trunc`, `fmod`, `modf`, `frexp`, `ldexp`, `isclose`, `isfinite`, `isinf`, `isnan`, `factorial`, `gcd`, `lcm`, `comb`, `perm`, `prod`, `hypot`, `dist`, `fsum`, `erf`, `erfc`, `gamma`, `lgamma`, `degrees`, `radians` | floats are single precision, about 7 digits, and `fsum` is close, not exact. Integers hold 63 bits; a larger result raises `OverflowError` |
| `random` | `seed`, `random`, `randint`, `randrange`, `uniform`, `choice`, `choices`, `sample`, `shuffle`, `gauss`, `normalvariate`, `expovariate`, `triangular`, `getrandbits`, `randbytes` | `getrandbits` gives at most 32 bits. A seed does not give the same numbers as in CPython |
| `re` | `compile`, `match`, `search`, `fullmatch`, `findall`, `finditer`, `split`, `sub`, `escape`, also as methods of a compiled pattern (except `escape`); on a match `group`, `groups`, `start`, `end`, `span`, `m[1]` | see [Regular expressions](#regular-expressions) |
| `struct` | `pack`, `unpack`, `pack_into`, `unpack_from`, `calcsize` | |
| `sys` | `argv`, `exit`, `modules`, `path`, `platform`, `version`, `byteorder`, `implementation` | no `stdin` / `stdout` |

Python files with a page of their own: [hashlib](hashlib.md),
[base64](base64.md), [time](time.md), [os](os.md), [asyncio](asyncio.md),
[socket](socket.md).

**Random numbers are not secrets.** `random` starts from a new seed at import,
but its generator is small and predictable. Use `os.urandom(n)` for keys,
passwords and tokens.

**Text and bytes.** `text.encode()` and `data.decode()` use UTF-8. `str`
counts bytes, not characters: `len('é')` is 2, and `s[0]` can be half a
character.

**Also there:** `property`, `filter`, `frozenset`, `str.partition`,
`str.rpartition`, `str.splitlines`, `str.center`. Dictionaries and sets keep no
order; use `OrderedDict` where it matters.

## Regular expressions

Supported: `.`, `^`, `$`, `|`, `(...)`, `(?:...)`, `[...]`, `[^...]`, `*`, `+`,
`?`, `{n}`, `{n,}`, `{n,m}`, their lazy forms (`*?`, `{1,3}?`), `\d \D \w \W
\s \S` and `\n \t \r \f \v`. What is supported gives the same result as in
CPython; `make test-python-stdlib` compares the two.

Everything else raises `ValueError` when the pattern is compiled: flags,
look-ahead and look-behind, named groups, back-references, `\b`, non-ASCII
characters inside `[...]` (write `(?:ä|ö)`), and `{n,m}` after a capturing
group (write `(?:...)`). There is no `subn`.

- `\d`, `\w` and `\s` know ASCII only.
- `sub(pattern, repl, text, count=0)`: `repl` is a text with `\1` or `\g<1>`, or
  a function that gets the match.
- `findall`, `sub` and `split` work on `str` or `bytes`, not a mix.
- Positions are byte positions, like the indexes of `str`.
- **Limits.** 32 nested groups, 63 capturing groups, 2048 bytes of pattern, 255
  repeats. A repeated or alternative part may not compile to more than 127
  bytes; for `x{0,m}` that is `m` of about 30. Past a limit: `ValueError`.
- A repeated single character or class (`.*`, `[^,]+`) may be as long as the
  text. A repeated group such as `(?:ab)*` raises `RuntimeError` (recursion)
  after several thousand rounds, `(a|b)*` after about a thousand.
- **A slow pattern can be stopped.** Nested repeats such as `(a+)+b` can take
  practically forever on a long text. Ctrl-C and the script's time limit end
  such a match.
