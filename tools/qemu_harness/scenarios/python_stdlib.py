"""test-python-stdlib: the standard modules and the `audit` / `webhook`
wrappers on the device (2026-12-22): math, collections, re, random, binascii,
hashlib, base64.  Known answers, the refusals, that Ctrl-C ends a runaway
regular expression, and that an app's own audit.py goes before the embedded one.
`re` is also compared with CPython's on patterns made up at random.
"""
import random
import re
import time
import warnings

from harness import PROMPT, QemuConsole, qemu_virt_argv

ABC = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
MILLION_A = "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"

# (name, code that prints, expected line)
# What docs/python_api/stdlib.md says is there, and is not there.
SURFACE = {
    "array": ("array", ""),
    "binascii": ("hexlify unhexlify a2b_base64 b2a_base64 crc32", ""),
    "collections": ("namedtuple OrderedDict deque defaultdict Counter", "ChainMap"),
    "gc": ("collect enable disable isenabled mem_free mem_alloc", ""),
    "io": ("StringIO BytesIO open", ""),
    "json": ("dumps loads dump load", ""),
    "math": ("pi e inf nan tau floor ceil trunc fmod modf frexp ldexp isclose isfinite isinf isnan factorial "
             "erf erfc gamma lgamma degrees radians hypot gcd lcm comb perm prod dist isqrt fsum cbrt exp2 log1p", "nextafter _m"),
    "random": ("seed random randint randrange uniform choice getrandbits shuffle sample choices gauss "
               "normalvariate expovariate triangular randbytes", "betavariate"),
    "re": ("compile match search fullmatch sub split findall finditer escape", "IGNORECASE subn"),
    "struct": ("pack unpack pack_into unpack_from calcsize", ""),
    "sys": ("argv exit modules path platform version byteorder implementation", "stdin stdout"),
}

CHECKS = [
    ("math", "import math; print(math.floor(2.7), math.ceil(2.1), math.factorial(10), "
             "math.isclose(math.sin(math.pi / 6), 0.5, rel_tol=1e-5), math.isnan(math.nan))",
     "2 3 3628800 True True"),
    # Every function that comes from lib/libm or compiler_builtins, x1000.
    ("math-fns", "import math as m; print([round(v * 1000) for v in (m.sqrt(2), m.exp(1), m.log(10), "
                 "m.log2(8), m.log10(1000), m.pow(2, 0.5), m.expm1(1), m.sinh(1), m.cosh(1), m.tanh(1), "
                 "m.asinh(1), m.acosh(2), m.atanh(0.5), m.erf(1), m.erfc(1), m.gamma(5), m.lgamma(5), "
                 "m.atan2(1, 1), m.fmod(7, 4), m.ldexp(0.5, 3))])",
     "[1414, 2718, 2303, 3000, 3000, 1414, 1718, 1175, 1543, 762, 881, 1317, 549, 843, 157, "
     "24000, 3178, 785, 3000, 4000]"),
    ("math-split", "import math; print(math.modf(3.25), math.frexp(8.0), math.trunc(-2.5), math.degrees(math.pi))",
     "(0.25, 3.0) (0.5, 4) -2 180.0"),
    ("math-domain", "import math\\ntry:\\n math.sqrt(-1)\\nexcept ValueError:\\n print('DOMAIN')", "DOMAIN"),
    ("collections", "from collections import namedtuple, OrderedDict, deque; P = namedtuple('P', ['x', 'y']); "
                    "d = deque((), 3); d.append(1); d.append(2); print(P(1, 2).y, "
                    "list(OrderedDict([('b', 1), ('a', 2)])), d.popleft())",
     "2 ['b', 'a'] 1"),
    ("re", "import re; m = re.search('([a-z]+)-([0-9]+)', 'x bed-12 y'); "
           "print(m.group(1), m.group(2), m.span(), re.sub('[0-9]', '#', 'a1b2'), re.compile(',').split('a,b'))",
     "bed 12 (2, 8) a#b# ['a', 'b']"),
    ("random", "import random; random.seed(7); a = [random.randint(1, 6) for _ in range(20)]; random.seed(7); "
               "print(a == [random.randint(1, 6) for _ in range(20)], min(a) >= 1 and max(a) <= 6, "
               "0 <= random.random() < 1, random.choice('q'))",
     "True True True q"),
    ("binascii", "import binascii; print(binascii.hexlify(b'ab'), binascii.unhexlify('6162'))",
     "b'6162' b'ab'"),
    ("base64", "import base64; print(base64.b64encode(b'hello'), base64.b64decode('aGVsbG8='), "
               "base64.urlsafe_b64encode(b'\\xfb\\xff'), base64.urlsafe_b64decode('-_8='))",
     "b'aGVsbG8=' b'hello' b'-_8=' b'\\xfb\\xff'"),
    ("hashlib", "import hashlib; h = hashlib.sha256(b'a'); c = h.copy(); h.update(b'bc'); c.update(b'x'); "
                "print(h.hexdigest(), h.hexdigest() == hashlib.new('sha256', b'abc').hexdigest(), "
                "c.digest() == hashlib.sha256(b'ax').digest())",
     ABC + " True True"),
    ("hashlib-pieces", "import hashlib; h = hashlib.sha256()\\nfor _ in range(1000): h.update(b'a' * 1000)\\n"
                       "print(h.hexdigest())", MILLION_A),
    ("hashlib-md5", "import hashlib\\ntry:\\n hashlib.new('md5')\\nexcept ValueError:\\n print('NO_MD5')", "NO_MD5"),
    ("urandom", "import os; a = os.urandom(5000); b = os.urandom(5000); "
                "print(len(a), a != b, len(set(a)) > 200, len(set(a[4096:])) > 200, len(os.urandom(0)))",
     "5000 True True True 0"),
    ("urandom-negative", "import os\\ntry:\\n os.urandom(-1)\\nexcept ValueError:\\n print('NEGATIVE')", "NEGATIVE"),
    ("builtins", "print(sorted(frozenset([2, 1, 2])), list(filter(None, [0, 1, 2])), property.__name__)",
     "[1, 2] [1, 2] property"),
    # `property` was off until 2026-12-22: the text of a label could not be changed.
    ("gui-text", "import gui; w = gui.Label(0, 0, 'a'); w.text = 'new'; print(w.text, w._text)", "new new"),
    ("medimage", "import medimage; print(medimage.__name__)", "medimage"),
    ("math-more", "from math import gcd, hypot, comb; import math; print(gcd(12, 18), math.lcm(4, 6), hypot(3, 4), "
                  "comb(60, 30), math.isqrt(10 ** 18), math.prod([2, 3, 4]), round(math.hypot(3e30, 4e30) / 1e30))",
     "6 12 5.0 118264581564861424 1000000000 24 5"),
    ("random-more", "import random; random.seed(3); x = list(range(20)); random.shuffle(x); "
                    "print(sorted(x) == list(range(20)), x != sorted(x), len(set(random.sample(range(9), 9))), "
                    "random.choices('ab', [0, 1], k=3), -9 < random.gauss(0, 1) < 9)",
     "True True 9 ['b', 'b', 'b'] True"),
    ("defaultdict", "import json; from collections import defaultdict; d = defaultdict(list, {'k': [0]}); "
                    "d['k'].append(1); d['n'].append(2); print(sorted(d.items()), len(json.dumps(d)), d.get('zz'))",
     "[('k', [0, 1]), ('n', [2])] 23 None"),
    ("counter", "from collections import Counter; c = Counter('abracadabra'); c['a'] += 1; del c['b']; "
                "print(c.most_common(1), c['zz'], c.total(), sorted((c + Counter('zz')).items()))",
     "[('a', 6)] 0 10 [('a', 6), ('c', 1), ('d', 1), ('r', 2), ('z', 2)]"),
    ("crc32", "import binascii; print(hex(binascii.crc32(b'123456789')), "
              "binascii.crc32(b'6789', binascii.crc32(b'12345')) == binascii.crc32(b'123456789'))", "0xcbf43926 True"),
    ("audit", "import audit; n = audit.count(); audit.log('agent_request', 'stdlib-test'); "
              "print(audit.count() > n)", "True"),
    ("audit-name", "import audit\\ntry:\\n audit.log('made_up', 'x')\\nexcept ValueError:\\n print('REFUSED')",
     "REFUSED"),
    ("webhook", "import webhook; print(webhook.count(), len(webhook.sign({'a': 1})), "
                "webhook.send(99, 'test', 'x'))", "0 32 False"),
]


# Programs of several lines or with backslashes: (name, source, expected output).
PROGRAMS = [
    ("text-bytes", r"""
print('\xc3\xa9'.encode() == b'\xc3\xa9', b'ab'.decode(), 'a=b=c'.partition('='), 'a\nb'.splitlines(), 'x'.center(3) + '|')
""", "True ab ('a', '=', 'b=c') ['a', 'b']  x |"),
    ("math-overflow", """
import math
try:
    print(math.perm(40))
except OverflowError:
    print('TOO_BIG')
""", "TOO_BIG"),
    ("re-more", r"""
import re
print(re.findall(r'(\d+)-(\d+)', '1-2 30-4'), [m.start() for m in re.finditer('a', 'aba')])
print(re.fullmatch('a|ab', 'ab')[0], re.split(', *', 'a, b,c', maxsplit=1), re.sub('a', 'x', 'aaa', count=2))
print(re.escape('a.b'), re.findall(r'\d{4}-\d\d', 'on 2026-12 at'))
""", r"""[('1', '2'), ('30', '4')] [0, 2]
ab ['a', 'b,c'] xxa
a\.b ['2026-12']"""),
    ("re-utf8", r"""
import re
e = str(b'\xc3\xa9', 'utf-8')
print(re.findall('.', 'a' + e) == ['a', e], re.sub(e + '+', '-', 'x' + e + e + 'y'), re.findall(b'[a-c]', b'abz'))
""", "True x-y [b'a', b'b']"),
    # Patterns that overran the stack or were read past their end by the stock compiler, and others that must be refused.
    ("re-refused", r"""
import re
def taken(p):
    try:
        re.compile(p)
        return True
    except ValueError:
        return False
print([p[:9] for p in ('(' * 200000, '(?:' * 9000 + ')' * 9000, '[a-', '[', '[^', '[a\\', '\\', 'a**', '*', 'a)', '(a',
    'a{300}', 'a{2,1}', '(?=a)', r'\b', '[z-a]', 'a\0', 'x' * 5000, '(a){2}') if taken(p)])
""", "[]"),
    # A match given to a callback is an object of its own: it is good after sub().
    ("re-kept-match", r"""
import re, gc
kept = []
r = re.sub('(b)', lambda m: kept.append(m) or r'\1', 'abab')
gc.collect()
fill = ['fill' + str(i) for i in range(2000)]
print(r, [(m.span(), m.group(1)) for m in kept])
""", r"a\1a\1 [((1, 2), 'b'), ((3, 4), 'b')]"),
    ("re-deep", """
import re
print(len(re.match('a*', 'a' * 200000)[0]), len(re.match('(?:ab)*', 'ab' * 2000)[0]))
try:
    re.match('(?:ab)*', 'ab' * 100000)
except RuntimeError:
    print('TOO_DEEP')
""", "200000 4000\nTOO_DEEP"),
]


def run_program(con, source, timeout=60):
    """A console line holds 512 characters, so the source goes over in pieces."""
    code = source.encode().hex()
    con.run("python -c H = []", timeout=30)
    for i in range(0, len(code), 440):
        con.run(f"python -c H.append('{code[i:i + 440]}')", timeout=30)
    return con.run("python -c import binascii; exec(binascii.unhexlify(''.join(H)).decode())", timeout=timeout)


def re_results(p, s):
    try:
        r = re.compile(p)
    except (ValueError, re.error):
        return "E"
    m = r.match(s)
    f = r.fullmatch(s)
    return repr((r.findall(s), [x.span() for x in r.finditer(s)], r.sub("<\\g<0>>", s), r.split(s),
                 m and m.groups(), f and f.span()))


# The same function for the device.
RE_RESULTS = r"""import re
def T(p, s):
 try:
  r = re.compile(p)
 except ValueError:
  return "E"
 m = r.match(s)
 f = r.fullmatch(s)
 return repr((r.findall(s), [x.span() for x in r.finditer(s)], r.sub("<\\g<0>>", s), r.split(s), m and m.groups(), f and f.span()))
for i, c in enumerate(CASES):
 try:
  print("@%d" % i, T(c[0], c[1]))
 except Exception as e:
  print("@%d" % i, "X", repr(e))
"""
RE_ATOMS = ["a", "b", "c", ".", "[ab]", "[^a]", "[a-c]", r"\d", r"\w", r"\s", r"\S", r"[\d_]", r"\.", "-", "1", " ", r"\n",
            r"[a\-1]", "[]a]", "[^]a]", "[a-]", "[-a]", "[.*]", r"\\", r"[\\a]", "{"]
RE_REPEATS = ["", "", "", "", "*", "+", "?", "*?", "+?", "??", "{2}", "{1,2}", "{0,2}", "{2,}", "{1,3}?", "{,2}", "{0}"]


def random_pattern(rng, depth=0):
    out = ""
    for _ in range(rng.randint(1, 4)):
        kind = rng.random()
        if kind < 0.18 and depth < 2:
            out += "(?:" + random_pattern(rng, depth + 1) + ")" + rng.choice(RE_REPEATS)
        elif kind < 0.3 and depth < 2:
            out += "(" + random_pattern(rng, depth + 1) + ")" + rng.choice(RE_REPEATS[:10])
        elif kind < 0.36:
            out += rng.choice("^$")
        else:
            out += rng.choice(RE_ATOMS) + rng.choice(RE_REPEATS)
        if rng.random() < 0.1:
            out += "|"
    return out


def compare_re(con, seed, count=250):
    """Our `re` against CPython's on random patterns; a refused pattern is fine."""
    rng = random.Random(seed)
    cases = [(random_pattern(rng), "".join(rng.choice("aaabbc1.- _\n\\]{") for _ in range(rng.randint(0, 9))))
             for _ in range(count)]
    out = run_program(con, "CASES = " + repr(cases) + "\n" + RE_RESULTS)
    got = dict(re.findall(r"(?m)^@(\d+) (.*?)\r?$", out))
    failed, refused = [], 0
    with warnings.catch_warnings():
        warnings.simplefilter("ignore")
        for i, (p, s) in enumerate(cases):
            want, have = re_results(p, s), got.get(str(i))
            if have == "E" and want != "E":
                refused += 1
            elif have != want:
                failed.append(f"re {p!r} on {s!r}: Python {want}, device {have}")
    if refused > count // 8:
        failed.append(f"re refused {refused} of {count} patterns")
    return failed


def unseeded_first_draw():
    """yasmarang() of extmod/modrandom.c on its built-in start values."""
    pad, n, d, dat, u32 = 0xEDA4BABA, 69, 233, 0, 0xFFFFFFFF
    pad = (pad + dat + d * n) & u32
    pad = ((pad << 3) + (pad >> 29)) & u32
    d ^= ((pad << 31) + (pad >> 1)) & u32
    dat ^= (pad & 0xFF) ^ ((d >> 8) & 0xFF) ^ 1
    return (pad ^ (d << 5) ^ (pad >> 18) ^ (dat << 1)) & u32


def script(code):
    # One console line: newlines travel as \n inside an exec string.
    if "\\n" in code:
        return 'python -c exec("' + code + '")'
    return "python -c " + code


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    failed = []
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)

        def check(name, code, want):
            out = con.run(script(code), timeout=60)
            if want not in [line.strip() for line in out.splitlines()]:
                failed.append(f"{name}: wanted {want!r}, got {out.strip()[-400:]!r}")

        # The first draw of the boot: an unseeded generator always gives the
        # same one (the interpreter is shared, so this must come first).
        out = con.run("python -c import random; print('R=%d' % random.getrandbits(32))", timeout=60)
        draw = re.search(r"(?m)^R=(\d+)", out)
        if not draw or int(draw[1]) == unseeded_first_draw():
            failed.append(f"random is not seeded at import: {out.strip()[-300:]!r}")

        for name, code, want in CHECKS:
            check(name, code, want)

        for name, source, want in PROGRAMS:
            out = run_program(con, source)
            lines = [line.rstrip() for line in out.splitlines()]
            wanted = want.splitlines()
            if not any(lines[i:i + len(wanted)] == wanted for i in range(len(lines))):
                failed.append(f"{name}: wanted {want!r}, got {out.strip()[-400:]!r}")

        for module, (there, absent) in SURFACE.items():
            check(f"surface-{module}",
                  f"import {module} as m; print([n for n in '{there}'.split() if not hasattr(m, n)], "
                  f"[n for n in '{absent}'.split() if hasattr(m, n)])", "[] []")

        failed += compare_re(con, seed=20261222)[:5]

        # A runaway match is one native call; Ctrl-C must end it.
        con.send_line("python -c import re; print('START'); re.match('(a+)+b', 'a' * 40); print('RE_' + 'ENDED')")
        con.expect(r"\nSTART", timeout=60)
        time.sleep(2)
        con.send_raw(b"\x03")
        con.expect(r"KeyboardInterrupt|RE_ENDED", timeout=30)
        con.expect(PROMPT, timeout=30)
        if re.search(r"\nRE_ENDED", con.transcript()):
            failed.append("Ctrl-C did not end the match")

        # An app's own module of the same name goes first.
        con.run("mkdir /sandbox/own", timeout=60)
        con.run("write /sandbox/own/audit.py MINE = 41", timeout=60)
        check("own-module", "import sys; sys.modules.pop('audit'); sys.path.insert(0, '/sandbox/own'); import audit; print(audit.MINE + 1)", "42")
    assert not failed, "\n".join(failed)
    print(f"python_stdlib: {len(CHECKS) + len(PROGRAMS) + len(SURFACE) + 4} checks passed")
