# Font library

Status 2026-11-28: QEMU-verified (`make test-fonts`), not yet run on a board.

**The GUI uses Inter by default** on an image built after `make font-packs`:
NXUI windows, window titles and the taskbar. Run `font default builtin` to
go back to the bitmap font (the choice is saved). An image built without the
packs has no Inter and uses the builtin font, as before. Screens with
medical widgets always use the builtin font.

## What it is

The display has one builtin typeface, Edge Neo, an 8×16 bitmap. The font
library adds **font packs**: typefaces converted on a host computer into a
small file (`.nxf`) that holds smooth, proportional letters already drawn at
the sizes the GUI uses. The device never reads TTF/OTF files.

| Family | Style | Where it comes from |
|---|---|---|
| `builtin` | Edge Neo 8×16 bitmap, fixed width | always present |
| `inter` | sans-serif, regular + bold | built into the kernel image when the packs exist at build time |
| `jetbrains-mono` | monospace, regular + bold | staged in `/system/fonts` on QEMU images |
| `noto-serif` | serif, regular + bold | staged in `/system/fonts` on QEMU images |

Build the starter packs once with `make font-packs` (needs network the first
time and Pillow, which the repo `.venv` has). Sources and licences:
`assets/fonts/SOURCES.md`.

## What uses a font pack

- NXUI windows: `font=<family>` on the window or on one widget
  (`docs/gui/nxui.md`), else the UI font.
- Window title bars and the taskbar: the UI font.
- Python: `gui.draw_text(..., font='inter')`, `gui.text_width(..., font=)`,
  `gui.fonts()` (`docs/python_api/gui.md`).

What stays on the builtin font, always:

- the text console, the agent chat view, the pager and the editors;
- the Python `gui` toolkit widgets (their layout counts 8-pixel cells);
- **every window that contains a medical widget** (vitals, alarm bar,
  waveforms, trends, imaging). Those screens are drawn exactly as before,
  whatever the UI font is.

### Enlarged builtin text (2026-11-29)

Edge Neo has one size, 8×16. Larger text, such as the vital values on a
monitor screen, used to be that bitmap enlarged and softened, which drew
diagonals as wavy steps. It is now filled from the glyph's outline with the
steps straightened: the same letter shapes in the same cell, with sharp
straight edges. Text width and height do not change, so no layout and no
value-fit decision changes. Normal-size text (the console, small labels) is
drawn as before.

    font smooth            show the setting
    font smooth off        back to the older enlargement, until reboot
    font smooth on         sharp outlines (the default)

The switch is for comparing the two on a display; it is not saved. Characters
outside ASCII keep the older enlargement. Status: host-tested
(`font_smooth` tests in `tests/kernel_unit_tests.rs`) and run under QEMU
(`make test-medical-gui`); not yet seen on a board, and the monitor screens
need a fresh look by the clinical reviewer because their pixels changed.

A character a pack does not have (CJK, Arabic, rare symbols) is drawn from
the builtin font and Unifont, in line with the rest of the text.

## Console

    font list                       families; * marks the UI font
    font info <family>              weights, sizes, source
    font license <family>           licence text of a built-in family
    font sample <family>            specimen on the display, any key closes
    font install <path.nxf>         check a pack and add it to /system/fonts
    font remove <family>            delete that family's pack files
    font default <family|builtin>   choose the UI font
    font smooth [on|off]            sharp enlargement of the builtin font

`install`, `remove` and `default` are audited configuration changes and are
refused when an agent, not a person, issues them. `install` reads the file
with the same access rules as `cat`; put the pack in `/var` first (SFTP or a
USB transfer). At most 8 pack files are kept.

A pack that fails its checks is refused with a code:

| Code | Meaning |
|---|---|
| FP01 | shorter than a pack header |
| FP02 | not a font pack (bad magic) |
| FP03 | length field does not match the file (truncated transfer) |
| FP04 | larger than 4 MiB |
| FP05 | checksum mismatch (damaged) |
| FP06 | bad family name |
| FP07 | bad weight |
| FP08 | no sizes, or more than 12 |
| FP09 | bad size entry |
| FP10 | bad glyph table |
| FP11 | a glyph is larger than 128×128 |
| FP12 | a glyph bitmap lies outside the file |
| FP13 | bad kerning table |

### Persistence

The UI font is saved in `/etc/font.conf`; installed packs are files. Both
survive a reboot only where the filesystem does. Board images use a new
random storage key on every boot by default, so there an installed pack and
the saved choice are gone after a reboot. With nothing saved the device
uses `inter` when it is built into the image, else the builtin font; a saved
family that is missing is reported once at boot
(`font: '<name>' not found, using inter`). On such a board
`font default builtin` therefore lasts until the next reboot.

## Making a pack

    tools/font_to_pack.py MyFont-Regular.ttf --family my-font --weight regular -o my-font-regular.nxf
    tools/font_to_pack.py MyFont-Bold.ttf    --family my-font --weight bold    -o my-font-bold.nxf
    tools/font_to_pack.py --check my-font-regular.nxf

- Family names are 1–23 characters of `a-z`, `0-9` and `-`. The file must be
  named `<family>-regular.nxf` or `<family>-bold.nxf`; `font install` names
  it for you.
- Sizes: text rows of 16, 32, 48, 64 and 96 pixels (text scale 1, 2, 3, 4
  and 6). Other scales use the next smaller size. Each is sized so capitals
  and the baseline match the builtin font's.
- Characters: Basic Latin, Latin-1, Latin Extended-A, common punctuation and
  symbols. `--ranges 0x370-0x3FF,0x400-0x45F` adds more (Greek, Cyrillic);
  mind the 4 MiB limit.
- `--mono` gives every glyph the same advance. Digits are always tabular.
- Without a bold pack, bold text is the regular weight drawn twice.
- Check the typeface's licence before shipping a pack
  (`assets/fonts/SOURCES.md`).

## For developers

| Piece | File |
|---|---|
| Pack format + bounded parser (pure, fuzzed) | `src/kernel/font_pack.rs` |
| Layout walk, clipping, default-font policy (pure) | `src/kernel/font_text.rs` |
| Registry: embedded + file packs, ambient face | `src/kernel/font_lib.rs` |
| `draw_text` / `text_width` | `src/kernel/font.rs` |
| Console verb | `src/kernel/font_cli.rs` |
| Converter and `--check` mirror | `tools/font_to_pack.py` |
| Host tests | `tests/font_pack_tests.rs`, `tests/python/test_font_to_pack.py` |
| QEMU gate | `make test-fonts` (`tools/qemu_harness/scenarios/fonts.py`) |

Design: `docs/superpowers/specs/2026-11-28-font-library-design.md`.

Known limits: NXUI layout still reserves widths in 8-pixel cells; no italic;
no complex-script shaping in packs; draw cost on the RK3588 at 1080p/4K is
unmeasured.
