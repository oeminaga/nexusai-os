#!/usr/bin/env python3
"""Open a NexusAI USB-export package with an independent AE-2 decoder.

2026-11-16, USB MTP recording export (plan
docs/superpowers/plans/2026-11-16-mtp-export-service.md Task 1).  pyzipper is
a separate WinZip AES implementation (AES-CTR, HMAC-SHA1 check, PBKDF2), so
an archive it opens is one 7-Zip/WinZip/Keka open too.

usage: zip_aes_check.py <zip> <passphrase> [--expect-file F]
Exit 0 and one "zip_aes_check: <name> OK <n> bytes" line per entry; exit 1 on
a bad password, a failed HMAC, or a mismatch with F.
"""
import argparse
import sys

try:
    import pyzipper
except ImportError:
    print("zip_aes_check: pyzipper missing (pip install pyzipper)", file=sys.stderr)
    sys.exit(2)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("zip")
    ap.add_argument("passphrase")
    ap.add_argument("--expect-file")
    a = ap.parse_args()
    want = None
    if a.expect_file:
        with open(a.expect_file, "rb") as fh:
            want = fh.read()
    try:
        with pyzipper.AESZipFile(a.zip) as z:
            z.setpassword(a.passphrase.encode())
            infos = z.infolist()
            if len(infos) != 1:
                print(f"zip_aes_check: expected 1 entry, got {len(infos)}", file=sys.stderr)
                return 1
            for info in infos:
                data = z.read(info.filename)
                if want is not None and data != want:
                    print(f"zip_aes_check: {info.filename} content MISMATCH", file=sys.stderr)
                    return 1
                print(f"zip_aes_check: {info.filename} OK {len(data)} bytes")
    except (RuntimeError, pyzipper.BadZipFile) as e:
        print(f"zip_aes_check: FAILED {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
