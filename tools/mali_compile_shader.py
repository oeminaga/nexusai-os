#!/usr/bin/env python3
"""Assemble a Valhall shader (.vasm) to a .valhallblob for assets/mali/shaders/.

Offline path (no on-device compiler): we drive Mesa's standalone Valhall
assembler from the vendored G610 Mesa checkout at `.state/mesa` (a blobless
sparse checkout of Saikatsaha1996/mesa-Panfrost-G610, 23.0-era — the same tree
genxml is generated from). build.rs::generate_mali_blobs then embeds any
`assets/mali/shaders/*.valhallblob` by file stem at compile time.

Usage:
    python3 tools/mali_compile_shader.py <in.vasm> <out.valhallblob>
    python3 tools/mali_compile_shader.py assets/mali/shaders/fullscreen_vs.vasm \
                                          assets/mali/shaders/fullscreen_vs.valhallblob

If the assembler is missing, restore it (it lives in the local Mesa git tree but
is sparse-excluded by default — `.state/mesa` is gitignored, so this is local):
    cd .state/mesa && git sparse-checkout add src/panfrost/bifrost/valhall

Validate the toolchain by re-assembling a known-good blob — this must be
byte-identical to the committed one:
    python3 tools/mali_compile_shader.py assets/mali/shaders/fullscreen_solid.vasm /tmp/x.blob
    cmp /tmp/x.blob assets/mali/shaders/fullscreen_solid.valhallblob

Note: asm.py's CLI is `asm.py [infile] outfile` — with a single positional it
treats the arg as the OUTPUT and reads source from stdin (and will truncate that
file). This wrapper always passes both, in order, to avoid that footgun.
"""
import os
import subprocess
import sys

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ASM = os.path.join(
    REPO, ".state", "mesa", "src", "panfrost", "bifrost", "valhall", "asm.py"
)
RESTORE = "cd .state/mesa && git sparse-checkout add src/panfrost/bifrost/valhall"


def main(argv):
    if len(argv) != 3:
        print(__doc__)
        return 2
    infile, outfile = argv[1], argv[2]
    if not os.path.exists(ASM):
        sys.stderr.write(
            f"error: Valhall assembler not found at {ASM}\n"
            f"restore it with:\n    {RESTORE}\n"
        )
        return 1
    if not os.path.exists(infile):
        sys.stderr.write(f"error: input shader not found: {infile}\n")
        return 1
    # Always pass infile AND outfile explicitly (asm.py reads stdin otherwise).
    return subprocess.call([sys.executable, ASM, infile, outfile])


if __name__ == "__main__":
    sys.exit(main(sys.argv))
