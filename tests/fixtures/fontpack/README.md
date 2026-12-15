# Font pack fixture

`fixture-regular.nxf` is a small `NXFP0001` font pack used by
`tests/font_pack_tests.rs` and `tests/python/test_font_to_pack.py`;
`fixture-regular.dump.txt` is the packer's own reading of it
(`tools/font_to_pack.py --check ... --dump ...`), which the kernel parser
must reproduce.

- Source: Inter 4.1, `extras/ttf/Inter-Regular.ttf` from
  `https://github.com/rsms/inter/releases/download/v4.1/Inter-4.1.zip`
  (sha256 `9883fdd4a49d4fb66bd8177ba6625ef9a64aa45899767dde3d36aa425756b11e`).
  Copyright 2016 The Inter Project Authors, SIL Open Font License 1.1
  (`assets/fonts/LICENSES/OFL-Inter.txt`; no Reserved Font Name). The TTF is
  not committed.
- Built with Pillow 12.2.0 / FreeType 2.14.3 (RAQM layout):

      tools/font_to_pack.py Inter-Regular.ttf --family fixture --weight regular \
          --box 16,32 --only 0x20-0x7E -o tests/fixtures/fontpack/fixture-regular.nxf

A different FreeType may hint a pixel differently; regenerate the pack and
the dump together.
