#!/usr/bin/env python3
# native_decode.py — recover the RKNPU int4 native weight packing from the
# base64 output of native_probe.py. Paste the P1_IN/P1_OUT/P2_IN/P2_OUT lines
# (or pipe the whole probe log) into stdin.
#
# It (1) recovers the byte permutation out[j] = in[perm[j]] from P1, (2) checks
# that permutation against the documented native formula (N/64, K/32, 64, 32),
# (3) determines nibble order within a byte from P2, and (4) emits a ready-to-
# use pack function `pack_native(W, K, N)` for the DigiCyst int4 generator.
import sys, base64, re

K, N = 64, 64
NB = K * N // 2

def grab(log, tag):
    m = re.search(rf"^{tag}\s+([A-Za-z0-9+/=]+)\s*$", log, re.M)
    return base64.b64decode(m.group(1)) if m else None

def documented_perm(K, N):
    # native layout (N/64, K/32, 64, 32): output enumerates
    #   for nb in range(N//64): for kb in range(K//32):
    #     for n in range(64): for k in range(32):
    #        element (row = nb*64+n, col = kb*32+k)
    # Map that element to its byte offset in a normal [N][K] int4 buffer
    # (row-major, 2 cols/byte along K): off = (row*K + col)//2, nibble = col&1.
    order = []
    for nb in range(N // 64):
        for kb in range(K // 32):
            for n in range(64):
                for k in range(32):
                    row, col = nb * 64 + n, kb * 32 + k
                    order.append((row, col))
    return order  # element order the native buffer stores, K*N entries

def main():
    log = sys.stdin.read()
    p1i, p1o = grab(log, "P1_IN"), grab(log, "P1_OUT")
    if not p1i or not p1o:
        print("need P1_IN/P1_OUT lines from native_probe.py"); return
    # Byte-level permutation: for each output byte position j, which input
    # offsets carry that value? (values are offset&0xFF, so ambiguous every
    # 256 bytes — but NB=2048, so 8 candidates each; the structured native
    # order disambiguates by monotonic runs.)
    inv = {}
    for b, v in enumerate(p1i):
        inv.setdefault(v, []).append(b)
    perm = []
    for j, v in enumerate(p1o):
        cands = inv.get(v, [])
        perm.append(cands)  # list of candidate source byte offsets
    # Check documented formula: predicted source byte for output element e.
    doc = documented_perm(K, N)
    # Native stores 2 int4 per byte; output byte j holds native elements
    # 2j (low) and 2j+1 (high). Predicted source bytes for those elements:
    def elem_srcbyte(row, col): return (row * K + col) // 2
    ok = True
    for j in range(NB):
        e_lo, e_hi = 2 * j, 2 * j + 1
        want_lo = elem_srcbyte(*doc[e_lo])
        want_hi = elem_srcbyte(*doc[e_hi])
        # output byte j should equal input byte want_lo (if native packs the
        # same 2 K-neighbours) — verify the low-nibble source is a candidate.
        if want_lo not in perm[j]:
            ok = False
            if j < 8:
                print(f"mismatch j={j}: out={p1o[j]:#04x} "
                      f"cands={[hex(c) for c in perm[j]]} want_lo_byte={want_lo}")
    print("DOCUMENTED (N/64,K/32,64,32) byte formula:",
          "MATCHES" if ok else "does NOT match — see mismatches above")
    # Nibble order from P2 (in = 0xE1 everywhere).
    p2o = grab(log, "P2_OUT")
    if p2o:
        vals = set(p2o)
        if vals == {0x1E}:
            print("nibble order: PRESERVED (low=k even, high=k odd)")
        elif vals == {0xE1}:
            print("nibble order: SWAPPED within byte")
        else:
            print("nibble order: non-trivial, output byte values:",
                  sorted(hex(v) for v in vals)[:8])
    if ok:
        print("\n--- pack_native for DigiCyst (unsigned int4 + zero-point) ---")
        print(f"""
def pack_native(W, K, N):   # W[n][k] unsigned int4 (0..15)
    out = bytearray(K*N//2)
    j = 0
    for nb in range(N//64):
        for kb in range(K//32):
            for n in range(64):
                for k in range(0, 32, 2):
                    lo = W[nb*64+n][kb*32+k] & 0xF
                    hi = W[nb*64+n][kb*32+k+1] & 0xF
                    out[j] = (hi<<4) | lo   # flip if nibble order SWAPPED
                    j += 1
    return bytes(out)
""")

if __name__ == "__main__":
    main()
