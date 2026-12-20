# Board tables: where a driver gets its pins

Drivers no longer hard-code a board's pins, buses or addresses. The
values come from one table per board in `src/boards/`. A host tool
generates each table from the board's mainline Linux device tree blob.
The device never parses a device tree; it only reads the table that was
compiled in.

This change was made on 2026-12-16. Before it, the drivers carried the
Orange Pi 5B's values and gained `#[cfg(feature = "board-...")]`
exceptions for each other board. On the Orange Pi 5 Plus that caused
three faults:

- the 5B's I2C6 pin setup took over the 5 Plus USB-C VBUS enable and
  HDMI0 tx_on pins;
- the audio codec was looked for on the wrong bus and address;
- the HDMI input pins were set up at a wrong register address.

## Parts

| Path | What it is |
| --- | --- |
| `assets/boards/*.dtb` | The device tree blobs, unchanged. `SOURCES.md` there records where each came from and its sha256. |
| `assets/boards/supplements.json` | A few `*-gpios` values that newer mainline device trees have and our blobs lack. Each one cites its upstream source. |
| `tools/gen_board_desc.py` | The generator: a device tree reader in pure Python with no dependencies. |
| `src/boards/<board>.rs` | Generated tables. **Do not edit them.** The header names the blob, its sha256 and the number of supplements used. |
| `src/boards/orangepi_ai_station.rs` | The only hand-written table: the AI Station has no mainline device tree. It holds the values the drivers used before the tables existed. |
| `src/boards/mod.rs` | The table types, `current()` (chosen by board feature at compile time) and the register helper for pin functions. This module is pure: no MMIO and no `alloc`. |
| `tests/board_tables_tests.rs` | Host tests for the tables, described below. |
| `tests/python/test_gen_board_desc.py` | Tests for the generator and its `--check` mode. |

## Commands

```bash
make gen-boards     # regenerate every src/boards/<board>.rs
make lint-boards    # fail when a table differs from what its DTB gives now
python3 tools/gen_board_desc.py --dump rk3588-orangepi-5-plus   # extracted description as JSON
```

`make lint-boards` also runs as a pre-commit hook (`board-tables`) and
in CI.

## Rules

- **Never invent a pin.** Every value must come from one of three places:
  - a blob in `assets/boards/`;
  - a supplement that cites its upstream source;
  - for the AI Station only, the code that came before the tables.
- **Leave gaps empty.** If the device tree does not state something (for
  example a level-shifter enable), the field stays `None` or empty and a
  comment says so. A driver that needs a missing value skips its step
  and says so; it does not guess.
- **Polarity follows Linux.**
  - `Gpio::active_low` is the flag in the GPIO specifier.
  - For a `regulator-fixed`, the line is active low unless the node has
    `enable-active-high`, the same rule as Linux `of_gpio_flags_quirks`.
  - Drivers ask for a logical value, and `Gpio::physical(logical)` turns
    it into the pin level.
- **GPIO0 pins are special.**
  - GPIO0 A0..B3 sit in the PMU1 IOC, which `cru_rk3588::apply_pads`
    refuses.
  - GPIO0 B4..D7 sit in PMU2 and go through `iomux_rk3588::set_iomux`.
    That path has been proven on the board only for the I2C0-M2 and I2C2
    pins.
  - Every other bank uses BUS_IOC (`boards::bus_ioc_iomux`).

## Adding a board

1. **Add the blob.** Copy the board's compiled mainline `.dtb` into
   `assets/boards/`. Add a row to `assets/boards/SOURCES.md` with the
   upstream `.dts` URL, how you got the blob, and its sha256
   (`shasum -a 256`).
2. **Register it in the generator.** Add a line to `BOARDS` in
   `tools/gen_board_desc.py`:

   ```python
   ("<file>.dtb", "<module>", "<cargo feature or None>", "<short-name>")
   ```

3. **Declare the module.** In `src/boards/mod.rs`, add
   `#[rustfmt::skip] pub mod <module>;`. The generator's `--check`
   compares bytes, so rustfmt must leave the file alone. Also:
   - add a `const CURRENT` arm for the board feature, at the right place
     in the precedence chain;
   - add the table to `ALL`, and raise the array length to match.
4. **Generate the table.** Run `make gen-boards` and read the new table.
   Anything the generator found nothing for is empty. Check each gap
   against the board's schematic; only fill one from a device tree.
5. **Supplement if needed.** If a newer mainline device tree has a value
   that your blob lacks, add an entry to `supplements.json` with the
   upstream URL. Do not edit the table instead.
6. **Pin the values in tests.** Add host tests in
   `tests/board_tables_tests.rs` for the values the drivers use:
   - HDMI pins and tx_on;
   - PCIe reset and power lines;
   - codec bus and address, and its I2S link (controller, clock master,
     trcm mode, interrupt, headphone amplifier line);
   - USB-C and RTC addresses.

   If the board has a codec, give its board feature the matching codec
   feature (`codec-es8388` or `codec-es8316`). The test
   `codec_feature_matches_board_table` fails when the two disagree.
7. **Run the checks:**

   ```bash
   make lint-boards
   cargo test --locked --target "$(rustc -vV | sed -n 's/host: //p')" \
       --test board_tables_tests
   cargo check --target aarch64-unknown-none --features <board-feature>
   ```

If the new device tree contains a kind of block the generator does not
read yet, extend the matching `Desc` method in the generator, the type
in `mod.rs` and the renderer together. Then regenerate every table: an
older table that changes is a change in behaviour, and the commit
message must name it.

## What the host tests hold

`tests/board_tables_tests.rs` covers five things:

- **5B values.** The 5B table produces the same final IOC register state
  and pin levels as the constants the drivers used before 2026-12-16.
- **Other boards.** It pins the 5 Plus, 5 Ultra and AI Station values.
- **Codec features.** Each board feature in `Cargo.toml` carries the codec
  feature that its table's codec `compatible` names. The test reads
  `Cargo.toml` itself.
- **Register helper.** `bus_ioc_iomux` agrees with
  `iomux_rk3588::iomux_writes`.
- **Pin conflicts and hashes.** No pin is given two functions on one
  board, and every blob's sha256 matches its table header.
